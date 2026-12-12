//! Terminal agents (headless): the definition of a command-line agent the user adds by
//! name and command in the user settings (`ferrum.agent.terminalAgents`), which runs as a
//! chat whose body is a terminal.
//!
//! * [`parse`] reads the USER layer's value only and checks every field: a malformed entry
//!   is rejected WHOLE and listed ([`Rejected`]), never repaired; nothing partial runs.
//! * The name rule: ASCII letters, digits, space and `. _ - + ( )` only, so no look-alike
//!   letter of another script; a name whose [`skeleton`] equals a built-in agent's, a
//!   reserved name's or another configured agent's is refused (the earlier entry wins).
//!   `icon` is never `C` or `X`, the built-in agents' letters. The look-alike table cannot
//!   be complete: the lasting defence against impersonation is the mark shape that only
//!   Ferrum draws and "(terminal)" on every printed name.
//! * The environment rule: names that load code or choose the program
//!   ([`policy::loader_env`]) and names that differ only by case are refused; sizes are
//!   bounded. Environment values are never in a [`Rejected`] reason or in `Debug`.
//! * [`TerminalAgent::fingerprint`]: everything the user approves (host, the real program,
//!   both argument lists, the environment, name, icon, bell), domain-separated with lengths.
//! * Text from the settings or the program that the user sees is passed through
//!   [`policy::reveal`] and bounded: [`TerminalAgent::rows`], [`TerminalAgent::env_rows`],
//!   [`title_text`], [`notice_text`].

use std::collections::HashSet;
use std::fmt;

use ferrum_platform::cli::Program;
use serde_json::{Map, Value};

use crate::policy::{self, reveal};
use crate::sha256::Sha256;

/// The user setting that holds the list.
pub const KEY: &str = "ferrum.agent.terminalAgents";
/// The chat's agent id is this prefix and the definition's `id`.
pub const ID_PREFIX: &str = "term:";
/// The fixed Terminal entry's agent id (Terminal in chat: the user's shell, no definition).
/// `_` is never valid in a definition's `id` ([`valid_id`]), so no definition can take it.
pub const SHELL_ID: &str = "term:_shell";
/// The Terminal entry's printed name (its index `agentName`, its mark's name, its chats' name).
pub const SHELL_NAME: &str = "Terminal";
/// At most this many entries are read; the rest are rejected.
pub const MAX_AGENTS: usize = 32;
/// `id`: 1 to this many of `a-z`, `0-9`, `-`.
pub const ID_MAX: usize = 32;
/// `name`: 1 to this many characters.
pub const NAME_MAX: usize = 40;
/// `command`: at most this many bytes.
pub const COMMAND_MAX: usize = 1024;
/// `args` and `resumeArgs`: at most this many strings each.
pub const MAX_ARGS: usize = 64;
/// One argument: at most this many bytes.
pub const ARG_MAX: usize = 1024;
/// `args` and `resumeArgs` together: at most this many bytes.
pub const ARGS_TOTAL_MAX: usize = 8192;
/// `env`: at most this many entries.
pub const MAX_ENV: usize = 32;
/// An environment name: at most this many bytes.
pub const ENV_NAME_MAX: usize = 64;
/// An environment value: at most this many bytes.
pub const ENV_VALUE_MAX: usize = 1024;
/// A program's title, after [`reveal`]: at most this many characters.
pub const TITLE_MAX: usize = 120;
/// A program's notification, after [`reveal`]: at most this many characters.
pub const NOTICE_MAX: usize = 200;
/// At most this many [`Rejected`] entries: one per entry of the first [`MAX_AGENTS`], and one
/// summary for every entry after them.
pub const REJECTED_MAX: usize = MAX_AGENTS + 1;
/// The words for a refused environment name (never shown for a parsed definition, which
/// rejects it; a definition built by hand gets them).
pub const REFUSED_ENV: &str = "Ferrum refuses this variable: it loads code or chooses which program runs.";
/// The words beside an environment name that is on none of Ferrum's lists.
pub const UNKNOWN_ENV: &str = "Ferrum does not know this variable.";
/// Why [`parse`] refuses a name that is empty, longer than [`NAME_MAX`] or holds another
/// character (the add form words it by which of them).
pub const NAME_FORMAT_REASON: &str = "The name must be 1 to 40 ASCII letters, digits, spaces or . _ - + ( ).";
/// Why [`parse`] refuses a built-in agent's name, a look-alike of one, or a name that says it
/// is official, built in or Ferrum's.
pub const NAME_RESERVED_REASON: &str = "The name is a built-in agent's name or looks like one, or says it is official, built in or Ferrum's.";
/// Why [`parse`] refuses another agent's name or a look-alike of one.
pub const NAME_TAKEN_REASON: &str = "The name is another agent's name or looks like one.";
/// Names no other agent may take or imitate (compared by [`skeleton`]).
pub const RESERVED_NAMES: &[&str] = &["Claude Code", "Claude", "Codex", "Ferrum"];
/// No other agent's name may START with this name (compared as [`confusable`] compares).
pub const RESERVED_PREFIXES: &[&str] = &["Claude Code"];
/// Ferrum's words: no terminal or custom agent's name may hold one as a whole word (see
/// [`passes_for_reserved`]): a name may not claim to be official, built in, verified or
/// Ferrum's own.
pub const FERRUM_WORDS: &[&str] = &["official", "builtin", "verified", "ferrum", "vault", "native"];
/// The vendors' words: no terminal agent's name may hold one as a whole word. A custom ACP
/// agent may ("OpenAI Agent").
pub const VENDOR_WORDS: &[&str] = &["anthropic", "openai"];
/// The words of [`FERRUM_WORDS`] and [`VENDOR_WORDS`] that may not be followed by more letters
/// of the same word ("Vaulted", "Nativescript" pass); the others may be followed by `ly` or `s`.
const SHORT_WORDS: &[&str] = &["vault", "native"];

/// What a bell from the program means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BellMeans {
    #[default]
    Waiting,
    Done,
    Ignore,
}

impl BellMeans {
    fn word(self) -> &'static str {
        match self {
            BellMeans::Waiting => "waiting",
            BellMeans::Done => "done",
            BellMeans::Ignore => "ignore",
        }
    }
}

/// One valid definition. `Debug` prints the environment's names only.
#[derive(Clone, PartialEq, Eq)]
pub struct TerminalAgent {
    pub id: String,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub resume_args: Option<Vec<String>>,
    pub env: Vec<(String, String)>,
    pub icon: Option<char>,
    pub bell: BellMeans,
}

impl fmt::Debug for TerminalAgent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalAgent")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("resume_args", &self.resume_args)
            .field("env", &self.env_names())
            .field("icon", &self.icon)
            .field("bell", &self.bell)
            .finish()
    }
}

/// An entry that was not read, and why. `reason` names fields and environment NAMES, never
/// an environment value; `id` is set only when the entry's id is itself valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected {
    pub index: usize,
    pub id: Option<String>,
    pub reason: String,
}

/// The definitions in `value` and the entries rejected whole.
///
/// `value`: the USER layer's value of [`KEY`] (the caller passes nothing else). `other_names`:
/// the display names of the built-in and custom ACP agents.
pub fn parse(value: Option<&Value>, other_names: &[String]) -> (Vec<TerminalAgent>, Vec<Rejected>) {
    let mut agents: Vec<TerminalAgent> = Vec::new();
    let mut rejected = Vec::new();
    let list = match value {
        None | Some(Value::Null) => return (agents, rejected),
        Some(Value::Array(list)) => list,
        Some(_) => {
            rejected.push(Rejected { index: 0, id: None, reason: format!("The setting {KEY} must be a list.") });
            return (agents, rejected);
        }
    };
    for (index, v) in list.iter().enumerate() {
        if index >= MAX_AGENTS {
            // one summary for the rest, so the list of rejections stays bounded
            let more = list.len() - MAX_AGENTS;
            rejected.push(Rejected {
                index,
                id: None,
                reason: format!("{more} more entries are not read: only the first {MAX_AGENTS} terminal agents are read."),
            });
            break;
        }
        let id = v.get("id").and_then(Value::as_str).filter(|s| valid_id(s)).map(str::to_string);
        match entry(v, &agents, other_names) {
            Ok(a) => agents.push(a),
            Err(reason) => rejected.push(Rejected { index, id, reason }),
        }
    }
    (agents, rejected)
}

fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= ID_MAX && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || " ._-+()".contains(c)
}

/// An environment name a terminal agent may set: letters, digits and `_`, not starting with a
/// digit, at most [`ENV_NAME_MAX`] bytes (also the server's check of a remote start).
pub fn valid_env_name(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty()
        && b.len() <= ENV_NAME_MAX
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// What a terminal agent never inherits from the environment of the process that starts it
/// (Ferrum or `ferrum-server`), as `ferrum_term::TerminalConfig::env_remove` takes it: every
/// name that starts with `FERRUM_`, in any letter case. That covers the Vault's local address
/// (`launchguard::VAULT_URL_VAR`, any case: the rule that no agent ever gets a Vault
/// address or a key) and every other variable of Ferrum's own.
/// The terminal-agent code sets no `FERRUM_` name itself on purpose, and a definition cannot
/// (every `FERRUM_` name is refused). Every spawn of a terminal agent, local and remote, uses
/// this list and [`removed_from_inherited`].
pub const INHERITED_ENV_REMOVED: &[&str] = &["FERRUM_*"];

/// `name` is one a terminal agent never inherits ([`INHERITED_ENV_REMOVED`]): it starts with
/// `FERRUM_`, ASCII case ignored. For a list of variables the spawn passes on by itself (the
/// server's captured login environment).
pub fn removed_from_inherited(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 7 && b[..7].eq_ignore_ascii_case(b"FERRUM_")
}

/// A bare program name or an absolute path (`/...`, `C:\...`, `C:/...`), and nothing the
/// resolver would refuse later: no control character or `"` anywhere; in a bare name and in
/// the last part of a drive path no `:` (a drive-relative path or an alternate data stream),
/// not `.` or `..`, no space at either end, no dot at the end, not a Windows device name.
fn command_ok(c: &str) -> bool {
    if c.chars().any(char::is_control) || c.contains('"') {
        return false;
    }
    if c.starts_with('/') {
        return true;
    }
    let b = c.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    let last = if drive {
        if c[2..].contains(':') {
            return false;
        }
        c.rsplit(['\\', '/']).next().unwrap_or("")
    } else {
        if c.contains([':', '\\', '/']) {
            return false;
        }
        c
    };
    windows_file_name_ok(last)
}

fn windows_file_name_ok(n: &str) -> bool {
    if n.is_empty() || n == "." || n == ".." || n.starts_with(' ') || n.ends_with(['.', ' ']) {
        return false;
    }
    let stem = n.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit();
    !(numbered || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"))
}

/// An optional list of argument strings; `None` when absent or null.
fn arg_list(v: Option<&Value>, field: &str) -> Result<Option<Vec<String>>, String> {
    let list = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(format!("{field} must be a list of strings.")),
    };
    if list.len() > MAX_ARGS {
        return Err(format!("{field} holds more than {MAX_ARGS} arguments."));
    }
    let mut out = Vec::with_capacity(list.len());
    for (i, a) in list.iter().enumerate() {
        let Some(a) = a.as_str() else { return Err(format!("Argument {} of {field} is not a string.", i + 1)) };
        if a.len() > ARG_MAX {
            return Err(format!("Argument {} of {field} is longer than {ARG_MAX} bytes.", i + 1));
        }
        if a.contains('\0') {
            return Err(format!("Argument {} of {field} holds a NUL character.", i + 1));
        }
        out.push(a.to_string());
    }
    Ok(Some(out))
}

/// The environment rule. Reasons name a variable only once its name is valid, and never a
/// value.
fn env_of(v: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let map: &Map<String, Value> = match v {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(m)) => m,
        Some(_) => return Err("env must be an object of names and string values.".into()),
    };
    if map.len() > MAX_ENV {
        return Err(format!("env holds more than {MAX_ENV} variables."));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(map.len());
    for (name, value) in map {
        if !valid_env_name(name) {
            return Err(format!("An environment name is not valid: names are letters, digits and _, not starting with a digit, at most {ENV_NAME_MAX} bytes."));
        }
        let Some(value) = value.as_str() else { return Err(format!("The value of {name} is not a string.")) };
        if value.len() > ENV_VALUE_MAX {
            return Err(format!("The value of {name} is longer than {ENV_VALUE_MAX} bytes."));
        }
        if value.contains('\0') {
            return Err(format!("The value of {name} holds a NUL character."));
        }
        if policy::loader_env(name) {
            return Err(format!("{name} cannot be set for a terminal agent: it loads code or chooses which program runs."));
        }
        if policy::locale_env(name) && value.contains(['/', '\\']) {
            return Err(format!("{name} cannot hold a path for a terminal agent: a locale value with / or \\ loads locale data from there."));
        }
        if !seen.insert(name.to_ascii_uppercase()) {
            return Err(format!("{name} is set twice (names that differ only by case are the same variable on Windows)."));
        }
        out.push((name.clone(), value.to_string()));
    }
    // one order whatever the settings file's order or serde_json's map type
    out.sort_by_key(|(n, _)| n.to_ascii_uppercase());
    Ok(out)
}

fn entry(v: &Value, earlier: &[TerminalAgent], other_names: &[String]) -> Result<TerminalAgent, String> {
    let Some(o) = v.as_object() else { return Err("A terminal agent must be an object.".into()) };
    let id = o.get("id").and_then(Value::as_str).unwrap_or("");
    if !valid_id(id) {
        return Err(format!("The id must be 1 to {ID_MAX} of a-z, 0-9 and -."));
    }
    if earlier.iter().any(|a| a.id == id) {
        return Err(format!("The id {id} is taken by an earlier terminal agent."));
    }
    let name = o.get("name").and_then(Value::as_str).unwrap_or("");
    if name.is_empty() || name.chars().count() > NAME_MAX || !name.chars().all(name_char) {
        return Err(NAME_FORMAT_REASON.into());
    }
    let sk = skeleton(name);
    if sk.is_empty() {
        return Err("The name must hold a letter or a digit.".into());
    }
    if !passes_for_reserved(name, &[], true) {
        return Err(NAME_RESERVED_REASON.into());
    }
    if other_names.iter().any(|o| confusable(name, o)) || earlier.iter().any(|a| confusable(name, &a.name)) {
        return Err(NAME_TAKEN_REASON.into());
    }
    let command = match o.get("command") {
        Some(Value::String(c)) => c.as_str(),
        _ => return Err("command must be a program name or an absolute path.".into()),
    };
    if command.is_empty() || command.len() > COMMAND_MAX || command.contains('\0') {
        return Err(format!("command must be 1 to {COMMAND_MAX} bytes without a NUL character."));
    }
    if !command_ok(command) {
        return Err("command must be a program name or an absolute path, one program and never a command line, and a name Windows can run.".into());
    }
    let args = arg_list(o.get("args"), "args")?.unwrap_or_default();
    let resume_args = arg_list(o.get("resumeArgs"), "resumeArgs")?;
    let total: usize = args.iter().chain(resume_args.iter().flatten()).map(String::len).sum();
    if total > ARGS_TOTAL_MAX {
        return Err(format!("args and resumeArgs together hold more than {ARGS_TOTAL_MAX} bytes."));
    }
    let env = env_of(o.get("env"))?;
    let icon = match o.get("icon") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let mut cs = s.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) if c.is_ascii_alphanumeric() && !matches!(c, 'C' | 'c' | 'X' | 'x') => Some(c),
                (Some('C' | 'c' | 'X' | 'x'), None) => return Err("icon cannot be C or X: those are the built-in agents' letters.".into()),
                _ => return Err("icon must be one ASCII letter or digit.".into()),
            }
        }
        Some(_) => return Err("icon must be one ASCII letter or digit.".into()),
    };
    let bell = match o.get("bell") {
        None | Some(Value::Null) => BellMeans::default(),
        Some(Value::String(s)) if s == "waiting" => BellMeans::Waiting,
        Some(Value::String(s)) if s == "done" => BellMeans::Done,
        Some(Value::String(s)) if s == "ignore" => BellMeans::Ignore,
        Some(_) => return Err("bell must be \"waiting\", \"done\" or \"ignore\".".into()),
    };
    Ok(TerminalAgent { id: id.into(), name: name.into(), command: command.into(), args, resume_args, env, icon, bell })
}

/// Is `agent` (a chat's agent id) a terminal agent's?
pub fn is_terminal_id(agent: &str) -> bool {
    agent.starts_with(ID_PREFIX)
}

/// The name as compared for look-alikes: lower case, letters and digits only, `0` read as
/// `o`, `1` and `i` as `l`. Before that the name is decomposed (NFKD: fullwidth and other
/// compatibility forms become their plain letters, accented letters their base letter),
/// characters that show nothing (combining and enclosing marks, format and control
/// characters, everything [`reveal`] makes visible) are dropped, and the Cyrillic and Greek
/// letters that look like an ASCII letter become that letter. Spaces and punctuation are
/// dropped; a letter of another script stays itself.
pub fn skeleton(name: &str) -> String {
    base(name, false)
}

fn base(name: &str, paren_is_c: bool) -> String {
    use unicode_normalization::UnicodeNormalization;
    let mut out = String::new();
    let mut buf = [0u8; 4];
    for c in name.nfkd() {
        if invisible(c, &mut buf) {
            continue;
        }
        if let Some(l) = letter(c, paren_is_c) {
            out.extend(l);
        }
    }
    out
}

/// A character that shows nothing: a combining or enclosing mark, a control character, or one
/// that [`reveal`] makes visible (format characters and the like). Dropped without a trace.
fn invisible(c: char, buf: &mut [u8; 4]) -> bool {
    unicode_normalization::char::is_combining_mark(c) || c.is_control() || reveal(c.encode_utf8(buf)).chars().count() > 1
}

/// What a visible character adds to a skeleton: its folded letter or digit, or `None` for
/// a space, punctuation or a symbol (a word boundary).
fn letter(c: char, paren_is_c: bool) -> Option<std::char::ToLowercase> {
    let c = look_alike(c).unwrap_or(c);
    if c.is_ascii_alphanumeric() {
        Some(fold(c).to_lowercase())
    } else if c == '(' && paren_is_c {
        Some('c'.to_lowercase())
    } else if !c.is_ascii() && c.is_alphanumeric() {
        Some(c.to_lowercase())
    } else {
        None
    }
}

fn fold(c: char) -> char {
    match c.to_ascii_lowercase() {
        '0' => 'o',
        '1' | 'i' => 'l',
        c => c,
    }
}

/// Cyrillic and Greek letters that look like an ASCII letter, as that letter.
///
/// Also Latin small capitals, IPA letters, letters with a stroke (which NFKD keeps), Cherokee,
/// Armenian and Coptic look-alikes, zeros of other scripts, regional indicator symbols, and
/// the ASCII marks `|`, `!` (as `l`) and `@` (as `a`), which only a custom agent's name can
/// hold. The table cannot be complete: the lasting defence is the mark only Ferrum draws and
/// "(terminal)" on every printed name.
fn look_alike(c: char) -> Option<char> {
    if ('\u{1F1E6}'..='\u{1F1FF}').contains(&c) {
        // regional indicator symbols A to Z
        return char::from_u32('a' as u32 + (c as u32 - 0x1F1E6));
    }
    Some(match c {
        'а' | 'А' | 'α' | 'Α' | '@' | 'ɑ' | 'ᴀ' | 'Ꭺ' => 'a',
        'В' | 'Β' => 'b',
        'с' | 'С' | 'ϲ' | 'Ϲ' | 'ᴄ' | 'Ꮯ' | 'ⲥ' => 'c',
        'ԁ' | 'Ԁ' | 'д' | 'Д' | 'ᴅ' | 'đ' | 'Ꭰ' => 'd',
        'е' | 'Е' | 'ε' | 'Ε' | 'ᴇ' | 'Ꭼ' | 'ҽ' => 'e',
        'һ' | 'Һ' | 'Н' | 'Η' | 'հ' => 'h',
        'і' | 'І' | 'ι' | 'Ι' => 'i',
        'ј' | 'Ј' => 'j',
        'к' | 'К' | 'κ' | 'Κ' => 'k',
        'ӏ' | 'Ӏ' | '|' | '!' | 'ǀ' | 'ı' | 'ɩ' | 'ł' | 'ʟ' => 'l',
        'М' | 'Μ' => 'm',
        'Ν' => 'n',
        'о' | 'О' | 'ο' | 'Ο' | 'ᴏ' | 'օ' | 'ⲟ' | 'ø' | '૦' | '०' | '๐' | '໐' => 'o',
        'р' | 'Р' | 'ρ' | 'Ρ' => 'p',
        'ԛ' | 'Ԛ' => 'q',
        'ѕ' | 'Ѕ' => 's',
        'Т' | 'τ' | 'Τ' => 't',
        'υ' | 'ᴜ' | 'ս' => 'u',
        'ν' | 'ᴠ' => 'v',
        'ԝ' | 'Ԝ' | 'ᴡ' | 'Ꮃ' => 'w',
        'х' | 'Х' | 'χ' | 'Χ' => 'x',
        'у' | 'У' | 'Υ' => 'y',
        'Ζ' => 'z',
        _ => return None,
    })
}

/// The letter pairs that read as one letter in a small sans-serif font: `rn` as `m`, `cl`
/// as `d`, `vv` as `w`, replaced once, left to right.
fn pairs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        let one = match (c, it.peek()) {
            ('r', Some('n')) => Some('m'),
            ('c', Some('l')) => Some('d'),
            ('v', Some('v')) => Some('w'),
            _ => None,
        };
        match one {
            Some(m) => {
                it.next();
                out.push(m);
            }
            None => out.push(c),
        }
    }
    out
}

/// The forms a name is compared in: its [`skeleton`] and the skeleton with `(` read as `c`,
/// each with the letter pairs of [`pairs`] folded.
fn keys(name: &str) -> Vec<String> {
    let mut k = vec![pairs(&base(name, false)), pairs(&base(name, true))];
    k.dedup();
    k.retain(|s| !s.is_empty());
    k
}

/// Do two names look alike: does a form of one equal a form of the other?
pub fn confusable(a: &str, b: &str) -> bool {
    let kb = keys(b);
    keys(a).iter().any(|k| kb.contains(k))
}

/// The look-alike keys of `b` ([`confusable`] compares these), for a caller that compares many
/// names with the same `b` (computed once).
pub fn look_alike_keys(b: &str) -> Vec<String> {
    keys(b)
}

/// [`confusable`] with `b`'s keys computed before ([`look_alike_keys`]).
pub fn confusable_with_keys(a: &str, kb: &[String]) -> bool {
    !a.is_empty() && keys(a).iter().any(|k| kb.contains(k))
}

/// `name` as words: the characters of its [`skeleton`], cut where a word ends: at a space,
/// punctuation or a symbol, at a lower-case letter followed by a capital ("ClaudeNative"),
/// before AND after the last capital of a run followed by a lower-case letter ("OpenAIAgent",
/// "OFFICIALcodex": extra cuts only add refusals), and between a
/// letter and a digit. Characters that show nothing are dropped WITHOUT a cut, so an invisible
/// character cannot split a word.
fn words(name: &str, paren_is_c: bool) -> Vec<String> {
    use unicode_normalization::UnicodeNormalization;
    let mut buf = [0u8; 4];
    let chars: Vec<char> = name.nfkd().filter(|c| !invisible(*c, &mut buf)).collect();
    let mut out: Vec<String> = vec![String::new()];
    let mut prev: Option<char> = None;
    // set at the last capital of a run before a lower-case letter: a cut after it too
    let mut cut_after = false;
    for (i, &c) in chars.iter().enumerate() {
        let Some(l) = letter(c, paren_is_c) else {
            prev = None;
            out.push(String::new());
            continue;
        };
        if let Some(p) = prev {
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            let last_capital = p.is_uppercase() && c.is_uppercase() && next_lower;
            let cut = (p.is_lowercase() && c.is_uppercase()) || last_capital || cut_after || (p.is_numeric() != c.is_numeric());
            cut_after = last_capital;
            if cut {
                out.push(String::new());
            }
        }
        out.last_mut().expect("never empty").extend(l);
        prev = Some(c);
    }
    out.retain(|w| !w.is_empty());
    out
}

/// The words joined, and whether a word starts at each position (`len + 1` entries).
fn joined(words: &[String]) -> (Vec<char>, Vec<bool>) {
    let text: Vec<char> = words.iter().flat_map(|w| w.chars()).collect();
    let mut cut = vec![false; text.len() + 1];
    let mut at = 0;
    cut[0] = true;
    for w in words {
        at += w.chars().count();
        cut[at] = true;
    }
    (text, cut)
}

/// Does `word` start at a word start of `text` and end at a word end? A long word (not in
/// [`SHORT_WORDS`]) may also end inside a word whose rest is `ly` or `s` ("Officially").
fn has_word(text: &[char], cut: &[bool], word: &[char], short: bool) -> bool {
    (0..text.len()).filter(|p| cut[*p]).any(|p| {
        let e = p + word.len();
        if e > text.len() || text[p..e] != *word {
            return false;
        }
        if cut[e] {
            return true;
        }
        let next = (e..=text.len()).find(|k| cut[*k]).unwrap_or(text.len());
        let rest: String = text[e..next].iter().collect();
        !short && (rest == "ly" || rest == "s")
    })
}

/// Does `name` start with one of [`RESERVED_PREFIXES`] (in a form of [`confusable`]), or hold
/// one of [`FERRUM_WORDS`] (and, with `vendor_words`, [`VENDOR_WORDS`]) as a whole word? A word
/// is looked for in the words as they are and with the letter pairs folded within each word.
fn claims(name: &str, vendor_words: bool) -> bool {
    let forms: Vec<String> = [false, true].iter().map(|p| pairs(&base(name, *p))).collect();
    let prefixed = RESERVED_PREFIXES.iter().any(|r| keys(r).iter().any(|k| forms.iter().any(|f| f.starts_with(k.as_str()))));
    if prefixed {
        return true;
    }
    let texts: Vec<(Vec<char>, Vec<bool>, bool)> = [false, true]
        .iter()
        .flat_map(|p| {
            let w = words(name, *p);
            let folded: Vec<String> = w.iter().map(|x| pairs(x)).collect();
            let (a, ac) = joined(&w);
            let (b, bc) = joined(&folded);
            [(a, ac, false), (b, bc, true)]
        })
        .collect();
    let list = FERRUM_WORDS.iter().chain(if vendor_words { VENDOR_WORDS } else { &[] });
    list.into_iter().any(|w| {
        let raw = base(w, false);
        let folded = pairs(&raw);
        let short = SHORT_WORDS.contains(w);
        texts.iter().any(|(t, c, is_folded)| {
            let word: Vec<char> = if *is_folded { folded.chars().collect() } else { raw.chars().collect() };
            has_word(t, c, &word, short)
        })
    })
}

/// May `name` (a terminal agent's or a custom ACP agent's) stand beside the built-in agents?
///
/// `false` when it looks like one of [`RESERVED_NAMES`] or `builtin_names` ([`confusable`]:
/// look-alike letters of other scripts, invisible characters, digits and letter pairs that
/// read as another letter), starts with one of [`RESERVED_PREFIXES`], or holds one of
/// [`FERRUM_WORDS`] as a whole word; with `vendor_words` (terminal agents) also one of
/// [`VENDOR_WORDS`]. A name in another script that looks like none of them passes.
pub fn passes_for_reserved(name: &str, builtin_names: &[String], vendor_words: bool) -> bool {
    !(RESERVED_NAMES.iter().any(|r| confusable(name, r)) || builtin_names.iter().any(|r| confusable(name, r)) || claims(name, vendor_words))
}

/// Fingerprint input: a length, then the bytes.
fn put(h: &mut Sha256, b: &[u8]) {
    h.update(&(b.len() as u64).to_le_bytes());
    h.update(b);
}

/// Fingerprint input: a count, then each item with its length.
fn put_list<'a>(h: &mut Sha256, items: impl ExactSizeIterator<Item = &'a [u8]>) {
    h.update(&(items.len() as u64).to_le_bytes());
    for b in items {
        put(h, b);
    }
}

impl TerminalAgent {
    /// The chat's agent id: `term:<id>`.
    pub fn agent_id(&self) -> String {
        format!("{ID_PREFIX}{}", self.id)
    }

    /// The arguments of a start: `resumeArgs` for Continue when set, else `args`.
    pub fn argv(&self, resume: bool) -> &[String] {
        match (&self.resume_args, resume) {
            (Some(r), true) => r,
            _ => &self.args,
        }
    }

    /// Everything the user approves: host, the real program, both argument lists, env, name, icon, bell.
    ///
    /// SHA-256 over a domain tag and, each with its length (lists with their count), the host
    /// key, `program.exec`, `program.pre`, `id`, `command`, `args`, `resumeArgs` (with whether
    /// it is set), every env name and value (sorted by name), `name`, `icon` and `bell`. The path is hashed, not
    /// the program's content.
    pub fn fingerprint(&self, host: &str, program: &Program) -> [u8; 32] {
        // every field by name: a field added later does not compile until it is hashed here
        let TerminalAgent { id, name, command, args, resume_args, env, icon, bell } = self;
        let mut h = Sha256::new();
        put(&mut h, b"ferrum terminal agent fingerprint 1");
        put(&mut h, host.as_bytes());
        put(&mut h, program.exec.as_os_str().as_encoded_bytes());
        put_list(&mut h, program.pre.iter().map(|a| a.as_encoded_bytes()));
        put(&mut h, id.as_bytes());
        put(&mut h, command.as_bytes());
        put_list(&mut h, args.iter().map(String::as_bytes));
        match resume_args {
            None => h.update(&[0]),
            Some(r) => {
                h.update(&[1]);
                put_list(&mut h, r.iter().map(String::as_bytes));
            }
        }
        // in one order, whatever order the settings file had
        let mut env: Vec<&(String, String)> = env.iter().collect();
        env.sort_by(|a, b| (a.0.to_ascii_uppercase(), &a.0, &a.1).cmp(&(b.0.to_ascii_uppercase(), &b.0, &b.1)));
        h.update(&(env.len() as u64).to_le_bytes());
        for (n, v) in env {
            put(&mut h, n.as_bytes());
            put(&mut h, v.as_bytes());
        }
        put(&mut h, name.as_bytes());
        put(&mut h, icon.map(String::from).unwrap_or_default().as_bytes()); // never empty when set
        put(&mut h, bell.word().as_bytes());
        h.finish()
    }

    /// What a start runs, one revealed row each: `exec`, every `pre` argument, then
    /// [`Self::argv`].
    pub fn rows(&self, program: &Program, resume: bool) -> Vec<String> {
        std::iter::once(reveal(&program.exec.to_string_lossy()))
            .chain(program.pre.iter().map(|a| reveal(&a.to_string_lossy())))
            .chain(self.argv(resume).iter().map(|a| reveal(a)))
            .collect()
    }

    /// The environment's names, in the definition's order.
    pub fn env_names(&self) -> Vec<&str> {
        self.env.iter().map(|(n, _)| n.as_str()).collect()
    }

    /// For the first-run dialog only: name, revealed value, and the words Ferrum shows beside
    /// it (see `flag`: none for plain data, a sentence for a flagged or an unknown name).
    pub fn env_rows(&self) -> Vec<(String, String, Option<&'static str>)> {
        self.env.iter().map(|(n, v)| (n.clone(), reveal(v), flag(n))).collect()
    }

    /// The name as printed outside the settings: never without "(terminal agent)".
    pub fn printed(&self) -> String {
        format!("{} (terminal agent)", reveal(&self.name))
    }

    /// The entry as the setting holds it ([`parse`] reads it back as the same definition).
    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), Value::from(self.id.as_str()));
        o.insert("name".into(), Value::from(self.name.as_str()));
        o.insert("command".into(), Value::from(self.command.as_str()));
        o.insert("args".into(), Value::from(self.args.clone()));
        if let Some(r) = &self.resume_args {
            o.insert("resumeArgs".into(), Value::from(r.clone()));
        }
        if !self.env.is_empty() {
            o.insert("env".into(), Value::Object(self.env.iter().map(|(n, v)| (n.clone(), Value::from(v.as_str()))).collect()));
        }
        if let Some(c) = self.icon {
            o.insert("icon".into(), Value::from(c.to_string()));
        }
        o.insert("bell".into(), Value::from(self.bell.word()));
        Value::Object(o)
    }
}

/// The words beside an allowed environment name, in three tiers, the stricter tier first:
/// Ferrum's sentence for a name that redirects the program's traffic, trust or files
/// ([`policy::flagged_env`]); `None` for a name known to be plain data ([`policy::plain_env`]);
/// [`UNKNOWN_ENV`] for every other name, because no list of dangerous names is complete. A
/// refused name ([`policy::loader_env`]) never gets here from [`parse`]; one built by hand
/// gets [`REFUSED_ENV`].
fn flag(name: &str) -> Option<&'static str> {
    // the stricter tier wins: refused, then flagged, then plain
    if policy::loader_env(name) {
        return Some(REFUSED_ENV);
    }
    if let Some(words) = policy::flagged_env(name) {
        return Some(words);
    }
    if policy::plain_env(name) {
        return None;
    }
    Some(UNKNOWN_ENV)
}

/// A new valid id for `name` that is not in `taken`.
pub fn id_from_name(name: &str, taken: &[String]) -> String {
    let mut base = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    base.truncate(ID_MAX);
    let mut base = base.trim_end_matches('-').to_string();
    if base.is_empty() {
        base = "agent".into();
    }
    if !taken.contains(&base) {
        return base;
    }
    (2..)
        .map(|n| {
            let suffix = format!("-{n}");
            let mut b = base.clone();
            b.truncate(ID_MAX - suffix.len());
            format!("{}{suffix}", b.trim_end_matches('-'))
        })
        .find(|id| !taken.contains(id))
        .unwrap_or_default()
}

/// Split the add form's argument line: spaces separate, double quotes group (and are
/// removed); nothing else is special (no backslash escapes, no variables, no globs).
pub fn split_args(line: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            ' ' if !quoted => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if quoted {
        return Err("A double quote is not closed.".into());
    }
    if in_word {
        out.push(cur);
    }
    Ok(out)
}

/// A character that shows nothing: Unicode white space and the blank Braille cell.
fn blank(c: char) -> bool {
    c.is_whitespace() || c == '\u{2800}'
}

/// `s` revealed, cut to `max` characters; an escape is kept whole or not at all.
fn revealed_within(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    let mut buf = [0u8; 4];
    for c in s.chars() {
        let r = reveal(c.encode_utf8(&mut buf));
        let k = r.chars().count();
        if n + k > max {
            break;
        }
        out.push_str(&r);
        n += k;
    }
    out
}

/// A program's title as Ferrum shows it: the first line with something visible, without
/// blank ends, revealed, at most [`TITLE_MAX`] characters. `None` when nothing is visible.
pub fn title_text(raw: &str) -> Option<String> {
    let line = raw.split(['\n', '\r']).map(|l| l.trim_matches(blank)).find(|l| !l.is_empty())?;
    Some(revealed_within(line, TITLE_MAX))
}

/// A program's notification as one line: every run of white space becomes one space,
/// `title: body`, revealed, at most [`NOTICE_MAX`] characters. No quotation marks are added
/// here.
pub fn notice_text(title: &str, body: &str) -> String {
    revealed_within(&notice_line(title, body), NOTICE_MAX)
}

/// A program's notification as one line, not yet revealed (every run of white space one space,
/// `title: body`): what [`notice_text`] reveals and [`quoted_notice`] quotes.
pub fn notice_line(title: &str, body: &str) -> String {
    let one_line = |s: &str| s.split(char::is_whitespace).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    let (t, b) = (one_line(title), one_line(body));
    match (t.is_empty(), b.is_empty()) {
        (false, false) => format!("{t}: {b}"),
        (false, true) => t,
        _ => b,
    }
}

/// Characters that read as a double quotation mark: typographic and
/// low-9 quotes, double and reversed primes, modifier-letter double primes and acute accents,
/// ornaments, CJK double primes and ditto marks, the fullwidth quote, the Hebrew gershayim and
/// the combining double acute and vertical line. Inside Ferrum's own quotation each is revealed
/// (`\u{201d}`), never shown as itself.
const QUOTE_LOOKALIKES: &[char] = &[
    '\u{02ba}', '\u{02dd}', '\u{02ee}', '\u{02f5}', '\u{02f6}', '\u{030b}', '\u{030e}', '\u{05f4}', '\u{1cd3}', '\u{201c}', '\u{201d}', '\u{201e}', '\u{201f}', '\u{2033}', '\u{2034}', '\u{2036}', '\u{2037}', '\u{2057}', '\u{275d}', '\u{275e}', '\u{275f}', '\u{2760}', '\u{2e42}', '\u{3003}', '\u{301d}', '\u{301e}', '\u{301f}', '\u{ff02}', '\u{1f676}', '\u{1f677}', '\u{1f678}',
];

/// `c` as [`reveal`] shows a hidden character: `\u{hhhh}`.
fn escape_form(c: char) -> String {
    format!("\\u{{{:04x}}}", c as u32)
}

/// A mark drawn onto the character before it (General Category M).
fn combining(c: char) -> bool {
    unicode_normalization::char::is_combining_mark(c)
}

/// A prepended mark (Grapheme_Cluster_Break=Prepend, the ones not revealed anyway): drawn
/// with the character after it.
fn prepended(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x0605 | 0x06dd | 0x070f | 0x0890 | 0x0891 | 0x08e2 | 0x110bd | 0x110cd)
}

/// `s`, a program's words, as the inside of Ferrum's own `"…"` (a toast's `says: "…"`): `\` shown
/// as `\\` and `"` as `\"`; every [lookalike quotation mark](QUOTE_LOOKALIKES) revealed as
/// `\u{…}`; hidden characters revealed as by [`reveal`]; a combining mark at the start put on
/// U+25CC (not on Ferrum's opening quote) and a combining or prepended mark at the end revealed
/// (not on its closing quote); at most [`NOTICE_MAX`] characters, every escape kept whole. Each
/// character is escaped before anything is revealed, so a `\u{…}` here is always one that
/// Ferrum revealed and the program's own text `\u{…}` reads `\\u{…}`. So the program's words
/// cannot close their quotation and go on as Ferrum's. The one function for every text that is
/// not Ferrum's inside Ferrum's quotation marks (also a chat title or an
/// agent's mode inside `“…”`).
pub fn quoted_notice(s: &str) -> String {
    let mut buf = [0u8; 4];
    let mut units: Vec<String> = Vec::new();
    if s.chars().next().is_some_and(combining) {
        units.push("\u{25cc}".into());
    }
    for c in s.chars() {
        units.push(match c {
            '\\' => "\\\\".into(),
            '"' => "\\\"".into(),
            c if QUOTE_LOOKALIKES.contains(&c) => escape_form(c),
            c => reveal(c.encode_utf8(&mut buf)),
        });
    }
    let mut n = 0;
    let kept = units
        .iter()
        .take_while(|u| {
            let k = u.chars().count();
            let fits = n + k <= NOTICE_MAX;
            if fits {
                n += k;
            }
            fits
        })
        .count();
    units.truncate(kept);
    // the end: a mark there would be drawn onto the closing quote
    while let Some(last) = units.last_mut() {
        let mut cs = last.chars();
        let (Some(c), None) = (cs.next(), cs.next()) else { break };
        if !(combining(c) || prepended(c)) {
            break;
        }
        *last = escape_form(c);
        n += last.chars().count() - 1;
        while n > NOTICE_MAX {
            match units.pop() {
                Some(u) => n -= u.chars().count(),
                None => break,
            }
        }
    }
    units.concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::path::PathBuf;

    /// The name reasons are the constants the add form words, and the format one
    /// names the bound it checks.
    #[test]
    fn the_name_reasons_are_the_constants() {
        assert!(NAME_FORMAT_REASON.contains(&format!(" 1 to {NAME_MAX} ")));
        let reason = |name: &str, others: &[String]| one_reason(json!({"id": "a", "name": name, "command": "x"}), others);
        assert_eq!(reason("", &[]).as_deref(), Some(NAME_FORMAT_REASON));
        assert_eq!(reason(&"n".repeat(NAME_MAX + 1), &[]).as_deref(), Some(NAME_FORMAT_REASON));
        assert_eq!(reason("Gem*ini", &[]).as_deref(), Some(NAME_FORMAT_REASON));
        assert_eq!(reason("Coclex", &[]).as_deref(), Some(NAME_RESERVED_REASON));
        assert_eq!(reason("Other One", &["Other One".into()]).as_deref(), Some(NAME_TAKEN_REASON));
        assert_eq!(reason("Gemini CLI", &[]), None);
    }

    /// Keys computed once compare as `confusable` does.
    #[test]
    fn keys_computed_once_compare_alike() {
        let kb = look_alike_keys("Codex");
        for name in ["Codex", "Coclex", "C0dex", "\u{0421}odex", "Codec", "My Codex", "", "Co\u{200b}dex"] {
            assert_eq!(confusable_with_keys(name, &kb), confusable(name, "Codex"), "{name:?}");
        }
    }

    fn one_reason(v: Value, others: &[String]) -> Option<String> {
        let (_, r) = parse(Some(&json!([v])), others);
        r.into_iter().next().map(|r| r.reason)
    }

    /// Every spelling of the Vault address, and every other `FERRUM_` name, is never
    /// inherited; other names are.
    #[test]
    fn no_ferrum_name_is_inherited_by_a_terminal_agent() {
        for n in ["FERRUM_VAULT_URL", "ferrum_vault_url", "Ferrum_Vault_Url", "FERRUM_STATE_DIR", "ferrum_x", "FERRUM_"] {
            assert!(removed_from_inherited(n), "{n}");
        }
        assert!(crate::launchguard::is_vault_url_var(crate::launchguard::VAULT_URL_VAR.as_ref()) && removed_from_inherited(crate::launchguard::VAULT_URL_VAR));
        for n in ["FERRUM", "FERRUMX", "XFERRUM_A", "PATH", "TERM_PROGRAM", ""] {
            assert!(!removed_from_inherited(n), "{n}");
        }
        assert_eq!(INHERITED_ENV_REMOVED, &["FERRUM_*"]);
    }

    fn base() -> Value {
        json!({"id": "gemini", "name": "Gemini CLI", "command": "gemini", "args": ["--yolo"], "resumeArgs": ["--resume"],
            "env": {"NO_COLOR": "0", "HTTPS_PROXY": "http://proxy:3128"}, "icon": "G", "bell": "done", "later": {"x": 1}})
    }

    fn one(v: Value) -> (Vec<TerminalAgent>, Vec<Rejected>) {
        parse(Some(&json!([v])), &[])
    }

    fn node() -> Program {
        Program { exec: PathBuf::from("/usr/bin/node"), pre: vec![OsString::from("/opt/gemini/index.js")] }
    }

    fn agent() -> TerminalAgent {
        let (a, r) = one(base());
        assert!(r.is_empty(), "{r:?}");
        a.into_iter().next().unwrap()
    }

    /// A name in alternating case: "Node_Options" style.
    fn mixed(n: &str) -> String {
        n.chars().enumerate().map(|(i, c)| if i % 2 == 0 { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect()
    }

    #[test]
    fn a_full_entry_parses() {
        let a = agent();
        assert_eq!(a.id, "gemini");
        assert_eq!(a.agent_id(), "term:gemini");
        assert!(is_terminal_id(&a.agent_id()) && !is_terminal_id("claude-code") && !is_terminal_id("gemini"));
        assert_eq!(a.name, "Gemini CLI");
        assert_eq!(a.command, "gemini");
        assert_eq!(a.args, vec!["--yolo".to_string()]);
        assert_eq!(a.resume_args, Some(vec!["--resume".to_string()]));
        assert_eq!(a.argv(false), ["--yolo".to_string()]);
        assert_eq!(a.argv(true), ["--resume".to_string()]);
        let mut names = a.env_names();
        names.sort();
        assert_eq!(names, vec!["HTTPS_PROXY", "NO_COLOR"]);
        assert_eq!(a.icon, Some('G'));
        assert_eq!(a.bell, BellMeans::Done);
        // what the add form writes reads back as the same definition
        let (b, r) = one(a.to_json());
        assert!(r.is_empty(), "{r:?}");
        assert!(b[0] == a);
        // the smallest entry, with the defaults
        let (m, r) = one(json!({"id": "a", "name": "A", "command": "/opt/a/bin/a"}));
        assert!(r.is_empty(), "{r:?}");
        assert_eq!((m[0].args.len(), m[0].resume_args.clone(), m[0].env.len(), m[0].icon, m[0].bell), (0, None, 0, None, BellMeans::Waiting));
        assert_eq!(m[0].argv(true), m[0].argv(false), "no resumeArgs: Continue has nothing else to run");
        assert!(one(json!({"id": "w", "name": "W", "command": "C:\\Tools\\w.exe", "resumeArgs": null, "bell": "ignore"})).1.is_empty());
        // no value, or null: no terminal agents and nothing rejected
        assert_eq!(parse(None, &[]).0.len() + parse(None, &[]).1.len(), 0);
        assert_eq!(parse(Some(&Value::Null), &[]).0.len() + parse(Some(&Value::Null), &[]).1.len(), 0);
        let (a, r) = parse(Some(&json!({"id": "x"})), &[]);
        assert!(a.is_empty() && r.len() == 1, "not a list: rejected, said");
        // the bounds themselves are allowed
        let (a, r) = one(json!({"id": "a".repeat(ID_MAX), "name": "N".repeat(NAME_MAX), "command": format!("/{}", "c".repeat(COMMAND_MAX - 1)),
            "args": vec!["a".repeat(ARG_MAX); 4], "resumeArgs": vec!["r".repeat(ARG_MAX); 4],
            "env": (0..MAX_ENV).map(|i| (format!("V{i:0>63}"), json!("v".repeat(ENV_VALUE_MAX)))).collect::<serde_json::Map<_, _>>()}));
        assert!(r.is_empty() && a.len() == 1, "{r:?}");
        let (a, r) = one(json!({"id": "a", "name": "A", "command": "a", "args": vec!["x"; MAX_ARGS], "resumeArgs": vec!["y"; MAX_ARGS]}));
        assert!(r.is_empty() && a.len() == 1, "{r:?}");
    }

    #[test]
    fn every_field_rule_rejects_the_whole_entry() {
        type Edit = Box<dyn Fn(&mut Value)>;
        fn set(k: &'static str, v: Value) -> Edit {
            Box::new(move |e: &mut Value| e[k] = v.clone())
        }
        fn drop(k: &'static str) -> Edit {
            Box::new(move |e: &mut Value| {
                e.as_object_mut().unwrap().remove(k);
            })
        }
        fn env(k: &'static str, v: Value) -> Edit {
            Box::new(move |e: &mut Value| e["env"][k] = v.clone())
        }
        let cases: Vec<(&str, Edit)> = vec![
            ("id upper case", set("id", json!("Gemini"))),
            ("id 33 chars", set("id", json!("a".repeat(33)))),
            ("id empty", set("id", json!(""))),
            ("id with the prefix", set("id", json!("term:x"))),
            ("id with a space", set("id", json!("a b"))),
            ("id not a string", set("id", json!(7))),
            ("no id", drop("id")),
            ("no name", drop("name")),
            ("name empty", set("name", json!(""))),
            ("name 41 chars", set("name", json!("N".repeat(41)))),
            ("name with a slash", set("name", json!("a/b"))),
            ("name of punctuation only", set("name", json!("( - )"))),
            ("no command", drop("command")),
            ("command empty", set("command", json!(""))),
            ("command with NUL", set("command", json!("gem\0ini"))),
            ("command 1025 bytes", set("command", json!(format!("/{}", "c".repeat(1024))))),
            ("command relative", set("command", json!("bin/gemini"))),
            ("command dot relative", set("command", json!("./gemini"))),
            ("command not a string", set("command", json!(["gemini"]))),
            ("65 args", set("args", json!(vec!["a"; 65]))),
            ("an arg of 1025 bytes", set("args", json!(["a".repeat(1025)]))),
            ("args and resumeArgs over 8192 bytes", Box::new(|e: &mut Value| {
                e["args"] = json!(vec!["a".repeat(1000); 5]);
                e["resumeArgs"] = json!(vec!["r".repeat(1000); 4]);
                e["resumeArgs"].as_array_mut().unwrap().push(json!("r".repeat(193)));
            })),
            ("an arg with NUL", set("args", json!(["a\0b"]))),
            ("an arg not a string", set("args", json!([1]))),
            ("args not a list", set("args", json!("--yolo"))),
            ("65 resume args", set("resumeArgs", json!(vec!["a"; 65]))),
            ("a resume arg with NUL", set("resumeArgs", json!(["\0"]))),
            ("33 env entries", set("env", json!((0..33).map(|i| (format!("V{i}"), json!("x"))).collect::<serde_json::Map<_, _>>()))),
            ("env name 1A", env("1A", json!("x"))),
            ("env name A-B", env("A-B", json!("x"))),
            ("env name 65 bytes", Box::new(|e: &mut Value| e["env"]["A".repeat(65)] = json!("x"))),
            ("env name empty", env("", json!("x"))),
            ("env value not a string", env("X", json!(1))),
            ("env value 1025 bytes", Box::new(|e: &mut Value| e["env"]["X"] = json!("v".repeat(1025)))),
            ("env value with NUL", env("X", json!("a\0b"))),
            ("env not an object", set("env", json!(["X=1"]))),
            ("icon of two letters", set("icon", json!("ab"))),
            ("icon not ASCII", set("icon", json!("é"))),
            ("icon a symbol", set("icon", json!("*"))),
            ("icon empty", set("icon", json!(""))),
            ("bell loud", set("bell", json!("loud"))),
            ("bell in upper case", set("bell", json!("Done"))),
            ("not an object", Box::new(|e: &mut Value| *e = json!("gemini"))),
        ];
        for (what, edit) in &cases {
            let mut e = base();
            edit(&mut e);
            let (a, r) = one(e);
            assert!(a.is_empty(), "{what}: accepted");
            assert_eq!(r.len(), 1, "{what}");
            assert_eq!(r[0].index, 0, "{what}");
            assert!(!r[0].reason.is_empty(), "{what}");
        }
        // a duplicate id: the earlier entry wins, the later one is rejected whole
        let mut second = base();
        second["name"] = json!("Other");
        let (a, r) = parse(Some(&json!([base(), second])), &[]);
        assert_eq!((a.len(), a[0].name.as_str()), (1, "Gemini CLI"));
        assert_eq!((r.len(), r[0].index, r[0].id.as_deref()), (1, 1, Some("gemini")));
        // a rejected entry names its id only when the id itself is valid
        let (_, r) = one(json!({"id": "Bad Id", "name": "x", "command": "x"}));
        assert_eq!(r[0].id, None);
    }

    #[test]
    fn a_terminal_agent_cannot_take_a_builtin_name_or_letter() {
        let builtins = vec!["Claude Code".to_string(), "Codex".to_string()];
        let with = |name: &str, icon: Option<&str>, others: &[String]| {
            let mut e = json!({"id": "x", "name": name, "command": "x"});
            if let Some(i) = icon {
                e["icon"] = json!(i);
            }
            parse(Some(&json!([e])), others)
        };
        for name in ["Claude Code", "claude  code", "CLAUDE-CODE", "C1aude Code", "Claude C0de", "CIaude Code", "Codex", "c0dex", "Ferrum",
            "Claude", " Claude ", "CODEX", "Fe rrum", "c(l)aude"]
        {
            for others in [&builtins[..], &[]] {
                let (a, r) = with(name, None, others);
                assert!(a.is_empty() && r.len() == 1, "{name:?} with {others:?}");
            }
        }
        // no character outside ASCII, so no look-alike letter of another script
        for name in ["\u{0421}laude Code", "Claude\u{00A0}Code", "Claude\u{200B}Code", "Gemini\u{00A0}CLI", "G\u{00E9}mini", "Gemini\tCLI"] {
            let (a, r) = with(name, None, &builtins);
            assert!(a.is_empty() && r.len() == 1, "{name:?}");
        }
        for icon in ["C", "c", "X", "x"] {
            let (a, r) = with("Gemini CLI", Some(icon), &builtins);
            assert!(a.is_empty() && r.len() == 1, "icon {icon}");
        }
        for name in ["Claude (work)", "Gemini CLI", "aider", "opencode 2", "my_agent+v1.2"] {
            let (a, r) = with(name, Some("G"), &builtins);
            assert!(r.is_empty() && a.len() == 1, "{name}: {r:?}");
        }
        assert_eq!(skeleton("C1aude C0de"), "claudecode");
        assert_eq!(skeleton("CIaude-Code"), "claudecode");
        assert_eq!(skeleton("Claude (work)"), "claudework");
    }

    #[test]
    fn two_agents_cannot_share_a_name() {
        let others = vec!["Fake Agent".to_string(), "Claude Code".to_string()];
        for name in ["Fake Agent", "fake agent", "FAKE-AGENT", "Fake  Agent", "fake_agent"] {
            let (a, r) = parse(Some(&json!([{"id": "f", "name": name, "command": "f"}])), &others);
            assert!(a.is_empty() && r.len() == 1, "{name}");
        }
        let (a, r) = parse(
            Some(&json!([
                {"id": "a", "name": "Aider", "command": "aider"},
                {"id": "b", "name": "aider", "command": "aider"},
                {"id": "c", "name": "A1der", "command": "aider"},
                {"id": "d", "name": "Aider Two", "command": "aider"}
            ])),
            &others,
        );
        assert_eq!(a.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), vec!["a", "d"]);
        assert_eq!(r.iter().map(|r| r.index).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(r[0].id.as_deref(), Some("b"));
    }

    #[test]
    fn loader_environment_names_are_refused() {
        const LIST: &[&str] = &[
            "FERRUM_X", "LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "PATH", "PATHEXT", "COMSPEC", "SystemRoot",
            "NoDefaultCurrentDirectoryInExePath", "HOME", "USERPROFILE", "XDG_CONFIG_HOME", "ZDOTDIR", "NODE_OPTIONS", "NODE_PATH",
            "ELECTRON_RUN_AS_NODE", "BASH_ENV", "ENV", "PROMPT_COMMAND", "PYTHONSTARTUP", "PYTHONPATH", "PYTHONHOME", "RUBYOPT", "RUBYLIB",
            "PERL5OPT", "PERL5LIB", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "DOTNET_STARTUP_HOOKS", "GIT_SSH", "GIT_SSH_COMMAND",
            "GIT_EXEC_PATH", "GIT_ASKPASS", "GIT_EDITOR", "GIT_PAGER", "GIT_EXTERNAL_DIFF", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0", "SSH_ASKPASS", "EDITOR", "VISUAL", "PAGER", "RUSTC_WRAPPER",
            "CARGO_BUILD_RUSTC_WRAPPER",
        ];
        for n in LIST.iter().map(|n| n.to_string()).chain(["Path", "ld_preload", "Node_Options", "GIT_CONFIG_KEY_0", "ferrum_x"].map(String::from)) {
            for name in [n.clone(), n.to_ascii_uppercase(), n.to_ascii_lowercase(), mixed(&n)] {
                let mut e = base();
                e["env"][&name] = json!("x");
                let (a, r) = one(e);
                assert!(a.is_empty() && r.len() == 1, "{name}");
                assert!(r[0].reason.contains(&name), "the reason names the variable: {:?}", r[0].reason);
            }
        }
        let mut e = base();
        e["env"]["GEMINI_MODEL"] = json!("x");
        e["env"]["NO_COLOR"] = json!("1");
        assert!(one(e).1.is_empty());
    }

    #[test]
    fn names_that_differ_only_by_case_are_refused() {
        let (a, r) = one(json!({"id": "a", "name": "A", "command": "a", "env": {"Foo": "1", "FOO": "2"}}));
        assert!(a.is_empty() && r.len() == 1, "{r:?}");
        let (a, r) = one(json!({"id": "a", "name": "A", "command": "a", "env": {"Foo": "1", "Bar": "2"}}));
        assert!(r.is_empty() && a.len() == 1, "{r:?}");
    }

    #[test]
    fn other_dangerous_names_pass_and_are_flagged() {
        let (a, r) = one(json!({"id": "a", "name": "A", "command": "a",
            "env": {"HTTPS_PROXY": "http://proxy:3128", "SSL_CERT_FILE": "/etc/c.pem", "NO_COLOR": "1", "MSG": "a\u{1b}[31mb\u{202e}"}}));
        assert!(r.is_empty(), "{r:?}");
        let rows = a[0].env_rows();
        let row = |n: &str| rows.iter().find(|r| r.0 == n).unwrap().clone();
        assert_eq!(row("HTTPS_PROXY"), ("HTTPS_PROXY".into(), "http://proxy:3128".into(), Some("redirects its network traffic")));
        assert!(row("SSL_CERT_FILE").2.is_some_and(|s| s.contains("certificates")));
        assert_eq!(row("NO_COLOR").2, None);
        assert_eq!(row("MSG").1, "a\\u{001b}[31mb\\u{202e}", "values are revealed");
    }

    #[test]
    fn more_than_32_entries_keep_the_first_32_and_reject_the_rest() {
        let list: Vec<Value> = (0..40).map(|i| json!({"id": format!("a{i}"), "name": format!("Agent {i}"), "command": "a"})).collect();
        let (a, r) = parse(Some(&Value::Array(list)), &[]);
        assert_eq!(a.len(), MAX_AGENTS);
        assert_eq!(a.last().unwrap().id, "a31");
        // The entries past the first 32 are one summary entry, not one each
        assert_eq!(r.iter().map(|r| r.index).collect::<Vec<_>>(), vec![32]); // was (32..40): one rejection per entry
        assert_eq!(r[0].id, None); // was Some("a32"): the summary names no entry
        assert!(r[0].reason.contains("8 more"), "{:?}", r[0].reason);
        // a huge list: the rejected list stays bounded
        let mut list: Vec<Value> = (0..100_000).map(|_| json!("bad")).collect();
        list[0] = json!({"id": "a", "name": "A", "command": "a"});
        let (a, r) = parse(Some(&Value::Array(list)), &[]);
        assert_eq!(a.len(), 1);
        assert!(r.len() <= REJECTED_MAX, "{}", r.len());
        assert!(r.last().unwrap().reason.contains("99968 more"), "{:?}", r.last());
    }

    #[test]
    fn a_rejection_reason_never_holds_an_env_value() {
        let canary = "zq7canary-1";
        let long = format!("{canary}{}", "v".repeat(1100));
        let entries = vec![
            json!({"id": "a", "name": "A", "command": "a", "env": {"NODE_OPTIONS": canary}}),
            json!({"id": "a", "name": "A", "command": "a", "env": {"X": long}}),
            json!({"id": "a", "name": "A", "command": "a", "env": {"X": format!("{canary}\0")}}),
            json!({"id": "a", "name": "A", "command": "a", "env": {"Foo": canary, "FOO": canary}}),
            json!({"id": "a", "name": "A", "command": "a", "env": {"1A": canary}}),
            json!({"id": "a", "name": "A", "command": "a", "env": (0..33).map(|i| (format!("V{i}"), json!(canary))).collect::<serde_json::Map<_, _>>()}),
            json!({"id": "a", "name": "Codex", "command": "a", "env": {"X": canary}}),
            json!({"id": "a", "name": "A", "command": "", "env": {"X": canary}}),
            json!({"id": "a", "name": "A", "command": "a", "icon": "C", "env": {"X": canary}}),
            json!({"id": "bad id", "name": "A", "command": "a", "env": {"X": canary}}),
        ];
        let n = entries.len();
        let (a, r) = parse(Some(&Value::Array(entries)), &[]);
        assert!(a.is_empty());
        assert_eq!(r.len(), n);
        for x in &r {
            assert!(!x.reason.contains("zq7canary") && !format!("{x:?}").contains("zq7canary"), "{x:?}");
        }
    }

    #[test]
    fn debug_prints_env_names_only() {
        let (a, _) = one(json!({"id": "a", "name": "A", "command": "a", "env": {"API_REGION": "zq7canary-env-1"}}));
        let d = format!("{:?}", a[0]);
        assert!(d.contains("API_REGION") && !d.contains("zq7canary"), "{d}");
        assert!(!format!("{a:#?}").contains("zq7canary"));
    }

    #[test]
    fn the_fingerprint_changes_with_every_part() {
        let a = agent();
        let p = node();
        let base = a.fingerprint("local", &p);
        assert_eq!(base, a.clone().fingerprint("local", &p.clone()), "the same definition, the same fingerprint");
        let edit = |f: &dyn Fn(&mut TerminalAgent)| {
            let mut b = a.clone();
            f(&mut b);
            b.fingerprint("local", &p)
        };
        let prog = |f: &dyn Fn(&mut Program)| {
            let mut q = p.clone();
            f(&mut q);
            a.fingerprint("local", &q)
        };
        let variants: Vec<(&str, [u8; 32])> = vec![
            ("host", a.fingerprint("wsl:Ubuntu", &p)),
            ("exec", prog(&|q| q.exec = PathBuf::from("/usr/local/bin/node"))),
            ("one pre argument", prog(&|q| q.pre[0] = OsString::from("/opt/other/index.js"))),
            ("a pre argument more", prog(&|q| q.pre.push(OsString::from("--x")))),
            ("no pre arguments", prog(&|q| q.pre.clear())),
            ("pre and args boundary", {
                let mut b = a.clone();
                b.args = vec![];
                let mut q = p.clone();
                q.pre.push(OsString::from("--yolo"));
                b.fingerprint("local", &q)
            }),
            ("command", edit(&|b| b.command = "/opt/gemini".into())),
            ("one arg", edit(&|b| b.args[0] = "--sandbox".into())),
            ("an arg more", edit(&|b| b.args.push("x".into()))),
            ("arg boundaries", edit(&|b| b.args = vec!["--y".into(), "olo".into()])),
            ("args moved to resume", edit(&|b| {
                b.args = vec![];
                b.resume_args = Some(vec!["--yolo".into(), "--resume".into()]);
            })),
            ("resume args", edit(&|b| b.resume_args = Some(vec!["--continue".into()]))),
            ("no resume args", edit(&|b| b.resume_args = None)),
            ("empty resume args", edit(&|b| b.resume_args = Some(vec![]))),
            ("an env name", edit(&|b| b.env[0].0 = "NO_COLOUR".into())),
            ("an env value", edit(&|b| b.env[0].1 = "1".into())),
            ("an env entry more", edit(&|b| b.env.push(("X".into(), "".into())))),
            ("env name and value boundary", edit(&|b| {
                let (n, v) = b.env[0].clone();
                b.env[0] = (format!("{n}{v}"), String::new());
            })),
            ("name", edit(&|b| b.name = "Gemini Work".into())),
            ("icon", edit(&|b| b.icon = Some('H'))),
            ("no icon", edit(&|b| b.icon = None)),
            ("bell", edit(&|b| b.bell = BellMeans::Waiting)),
            ("bell ignore", edit(&|b| b.bell = BellMeans::Ignore)),
        ];
        let mut seen = HashSet::from([base]);
        for (what, f) in &variants {
            assert_ne!(*f, base, "{what}");
            assert!(seen.insert(*f), "{what} collides with another variant");
        }
    }

    #[test]
    fn a_renamed_definition_has_another_fingerprint() {
        let a = agent();
        let mut b = a.clone();
        b.name = "Gemini Work".into();
        assert_ne!(a.fingerprint("local", &node()), b.fingerprint("local", &node()));
        // read from the settings, as a rename arrives
        let mut e = base();
        e["name"] = json!("Gemini Work");
        assert_ne!(one(e).0[0].fingerprint("local", &node()), a.fingerprint("local", &node()));
    }

    #[test]
    fn rows_give_the_real_program_one_argument_per_row() {
        let (a, r) = one(json!({"id": "g", "name": "G", "command": "gemini", "args": ["--model", "a b", "x\u{1b}]0;y"], "resumeArgs": ["--resume"]}));
        assert!(r.is_empty());
        assert_eq!(a[0].rows(&node(), false), vec!["/usr/bin/node", "/opt/gemini/index.js", "--model", "a b", "x\\u{001b}]0;y"]);
        assert_eq!(a[0].rows(&node(), true), vec!["/usr/bin/node", "/opt/gemini/index.js", "--resume"]);
        let p = Program { exec: PathBuf::from("/opt/a\u{202e}b"), pre: vec![] };
        assert_eq!(a[0].rows(&p, true), vec!["/opt/a\\u{202e}b", "--resume"]);
    }

    #[test]
    fn split_args_knows_spaces_and_double_quotes_only() {
        let ok = |s: &str| split_args(s).unwrap();
        assert_eq!(ok("a b  c"), vec!["a", "b", "c"]);
        assert_eq!(ok("  "), Vec::<String>::new());
        assert_eq!(ok(""), Vec::<String>::new());
        assert_eq!(ok(r#""a b" c"#), vec!["a b", "c"]);
        assert_eq!(ok(r#""""#), vec![""]);
        assert_eq!(ok(r#"x"y z"w"#), vec!["xy zw"]);
        assert_eq!(ok("'a b'"), vec!["'a", "b'"], "single quotes are characters");
        assert_eq!(ok(r#"a\ b"#), vec!["a\\", "b"], "a backslash is a character");
        assert_eq!(ok(r#"--x=$HOME;`id`|y"#), vec!["--x=$HOME;`id`|y"], "nothing is expanded");
        assert_eq!(ok("a\tb"), vec!["a\tb"], "only the space separates");
        assert!(split_args(r#"a "b"#).is_err());
    }

    #[test]
    fn title_text_reveals_and_bounds() {
        assert_eq!(title_text("build \u{1b}[31mok").as_deref(), Some("build \\u{001b}[31mok"));
        assert_eq!(title_text("\u{202e}gnp.exe").as_deref(), Some("\\u{202e}gnp.exe"));
        assert_eq!(title_text("first line\nsecond line").as_deref(), Some("first line"));
        assert_eq!(title_text("  padded  ").as_deref(), Some("padded"));
        let big = "x".repeat(1 << 20);
        assert_eq!(title_text(&big).unwrap().chars().count(), TITLE_MAX);
        let esc = "\u{1b}".repeat(1 << 20);
        let t = title_text(&esc).unwrap();
        assert!(t.chars().count() <= TITLE_MAX && t.ends_with('}') && !t.contains('\u{1b}'), "{t}");
    }

    #[test]
    fn a_blank_looking_title_is_no_title() {
        for t in ["", "\n\n", "\u{a0}\u{a0}\u{a0}", "\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}", "\u{3000}", " \u{a0}\u{2800}\u{3000}\u{2003}\r\n\u{2800}"] {
            assert_eq!(title_text(t), None, "{t:?}");
        }
        assert_eq!(title_text("\u{a0}\u{2800}ok\u{3000}").as_deref(), Some("ok"));
    }

    #[test]
    fn notice_text_is_one_revealed_line() {
        assert_eq!(notice_text("Build", "done\nnext line\u{1b}"), "Build: done next line\\u{001b}");
        assert_eq!(notice_text("", "hi"), "hi");
        assert_eq!(notice_text("Title", ""), "Title");
        assert_eq!(notice_text("say \"x\"", "\u{2028}a\r\n\tb\u{202e}"), "say \"x\": a b\\u{202e}");
        let n = notice_text(&"t".repeat(5000), &"b\n".repeat(5000));
        assert_eq!(n.chars().count(), NOTICE_MAX);
        assert!(!n.contains('\n'));
        let n = notice_text("", &"\u{7}".repeat(5000));
        assert!(n.chars().count() <= NOTICE_MAX && !n.contains('\u{7}'));
    }

    #[test]
    fn id_from_name_is_valid_and_unique() {
        let valid = |id: &str| !id.is_empty() && id.len() <= ID_MAX && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        assert_eq!(id_from_name("Gemini CLI", &[]), "gemini-cli");
        assert_eq!(id_from_name("Gemini CLI", &["gemini-cli".into()]), "gemini-cli-2");
        assert_eq!(id_from_name("Gemini CLI", &["gemini-cli".into(), "gemini-cli-2".into()]), "gemini-cli-3");
        assert_eq!(id_from_name("  (my)  agent!! ", &[]), "my-agent");
        assert_eq!(id_from_name("!!!", &[]), "agent");
        assert_eq!(id_from_name("\u{65e5}\u{672c}", &["agent".into()]), "agent-2");
        let long = "Very Long Name ".repeat(10);
        let taken: Vec<String> = vec![id_from_name(&long, &[])];
        for name in [long.as_str(), "Gemini CLI", "!!!", "x"] {
            for t in [&[][..], &taken[..]] {
                let id = id_from_name(name, t);
                assert!(valid(&id) && !t.contains(&id), "{name}: {id}");
                assert!(one(json!({"id": id, "name": "A", "command": "a"})).1.is_empty());
            }
        }
    }

    #[test]
    fn printed_always_says_terminal_agent() {
        for name in ["Gemini CLI", "Claude (work)", "aider"] {
            let (a, r) = one(json!({"id": "a", "name": name, "command": "a"}));
            assert!(r.is_empty());
            assert_eq!(a[0].printed(), format!("{name} (terminal agent)"));
        }
    }

    /// The classic ASCII confusables, also against the other agents' names and
    /// within the list; another agent's non-Latin name is compared by what it looks like.
    #[test]
    fn a_name_is_compared_by_what_it_looks_like() {
        for name in ["Claucle Cocle", "Coclex", "(laude Code", "(odex", "Ferrurn"] {
            let (a, r) = parse(Some(&json!([{"id": "x", "name": name, "command": "x"}])), &[]);
            assert!(a.is_empty() && r.len() == 1, "{name:?} was accepted");
        }
        for (other, name) in [("Work Agent", "Vvork Agent"), ("G\u{0435}mini", "Gemini"), ("\u{FF27}emini", "Gemini"), ("Gemi\u{200D}ni", "Gemini"),
            ("Modern", "Modem"), ("Gemini", "Gemlni")]
        {
            let (a, r) = parse(Some(&json!([{"id": "x", "name": name, "command": "x"}])), &[other.to_string()]);
            assert!(a.is_empty() && r.len() == 1, "{name:?} beside {other:?} was accepted");
        }
        let (a, r) = parse(
            Some(&json!([{"id": "a", "name": "Work Agent", "command": "a"}, {"id": "b", "name": "Vvork Agent", "command": "b"}])),
            &[],
        );
        assert_eq!((a.len(), r.len(), r[0].index), (1, 1, 1));
        assert!(confusable("Claucle Cocle", "Claude Code") && confusable("(odex", "Codex") && confusable("\u{0421}l\u{0430}ude", "Claude"));
        assert!(!confusable("Gemini", "Aider") && !confusable("\u{0410}\u{0433}\u{0435}\u{043D}\u{0442}", "Codex"));
    }

    /// A name may contain "Claude" or "Codex" but may not
    /// start with "Claude Code" or claim provenance.
    #[test]
    fn a_name_cannot_claim_to_be_a_builtin_or_official() {
        let try_name = |name: &str| parse(Some(&json!([{"id": "x", "name": name, "command": "x"}])), &[]);
        for name in ["Claude (work)", "Claude 2", "Codex (work)", "My codex", "Work Codex", "Gemini CLI", "aider"] {
            let (a, r) = try_name(name);
            assert!(r.is_empty() && a.len() == 1, "{name:?}: {r:?}");
        }
        for name in ["Claude Code 2", "Claude Code (official)", "ClaudeCode work", "Claude Coder", "Codex official", "Official Gemini",
            "Ferrum agent", "Built-in Helper", "Builtin", "Anthropic Agent", "OpenAI CLI", "Claude Vault", "Verified Agent", "Native Codex",
            "Codex by 0penAI", "0fficial"]
        {
            let (a, r) = try_name(name);
            assert!(a.is_empty() && r.len() == 1, "{name:?} was accepted");
        }
        assert!(passes_for_reserved("Codex (work)", &[], true) && !passes_for_reserved("Claude Code 2", &[], true)); // The vendor-words flag
        assert!(!passes_for_reserved("Gemini (official)", &[], true)); // The vendor-words flag
    }

    /// What the resolver would refuse is refused when the settings are read.
    #[test]
    fn a_command_the_resolver_would_refuse_is_rejected_at_once() {
        for c in ["C:foo", "a.exe:b", "C:\\tools\\a.exe:b", "CON", "nul", "com1", "LPT9", "NUL.exe", "Aux.txt", ".", "..", "gemini.", "gemini ",
            " gemini", "gem\nini", "gem\u{1b}ini", "gem\"ini", "C:\\tools\\gemini.", "C:\\tools\\gemini ", "C:\\tools\\CON", "/usr/bin/gem\nini"]
        {
            let (a, r) = one(json!({"id": "a", "name": "A", "command": c}));
            assert!(a.is_empty() && r.len() == 1, "{c:?} was accepted");
        }
        for c in ["gemini", "gemini.exe", "gemini-cli", "/usr/bin/gemini", "/opt/my tools/g", "C:\\Tools\\g.exe", "C:/Tools/g.exe", "console",
            "COM10", "nul2"]
        {
            let (a, r) = one(json!({"id": "a", "name": "A", "command": c}));
            assert!(r.is_empty() && a.len() == 1, "{c:?}: {r:?}");
        }
    }

    /// The fingerprint covers the id and does not depend on the order
    /// of the environment in the settings file.
    #[test]
    fn the_fingerprint_covers_the_id_and_not_the_env_order() {
        let a = agent();
        let mut b = a.clone();
        b.id = "gemini-2".into();
        assert_ne!(a.fingerprint("local", &node()), b.fingerprint("local", &node()));
        let mut c = a.clone();
        c.env.reverse();
        assert_eq!(a.fingerprint("local", &node()), c.fingerprint("local", &node()));
        let x = one(json!({"id": "a", "name": "A", "command": "a", "env": {"B_VAR": "1", "A_VAR": "2"}})).0;
        let mut y = x[0].clone();
        y.env.reverse();
        assert_eq!(x[0].fingerprint("local", &node()), y.fingerprint("local", &node()));
        assert_eq!(x[0].env_names(), vec!["A_VAR", "B_VAR"], "read in one order");
    }

    /// Refused (the entry is rejected), flagged
    /// in Ferrum's words, shown without comment; a name on no list is flagged as unknown.
    #[test]
    fn environment_names_fall_in_three_tiers() {
        for n in ["GIT_CONFIG_PARAMETERS", "npm_config_script_shell", "CLAUDE_CONFIG_DIR", "PYTHONWARNINGS", "SHELL", "Cargo_Home", "LUA_INIT",
            "dotnet_additional_deps", "SSLKEYLOGFILE", "CODEX_HOME"]
        {
            let (a, r) = one(json!({"id": "a", "name": "A", "command": "a", "env": {n: "x"}}));
            assert!(a.is_empty() && r.len() == 1, "{n}");
        }
        let flagged: &[(&str, &str)] = &[
            ("HTTPS_PROXY", "redirects its network traffic"),
            ("all_proxy", "redirects its network traffic"),
            ("NO_PROXY", "lets its traffic bypass the proxy"),
            ("SSL_CERT_FILE", "changes which certificates it trusts"),
            ("REQUESTS_CA_BUNDLE", "changes which certificates it trusts"),
            ("NODE_EXTRA_CA_CERTS", "changes which certificates it trusts"),
            ("NODE_TLS_REJECT_UNAUTHORIZED", "turns off certificate checks"),
            ("GIT_SSL_NO_VERIFY", "turns off certificate checks"),
            ("ANTHROPIC_BASE_URL", "sends its requests, your code and your key to this address"),
            ("OPENAI_BASE_URL", "sends its requests, your code and your key to this address"),
            ("GOOGLE_GEMINI_BASE_URL", "sends its requests, your code and your key to this address"),
            ("SSH_AUTH_SOCK", "changes which keys it signs or signs in with"),
            ("GOPROXY", "changes where it downloads code from"),
            ("RES_OPTIONS", "changes how it looks up host names"),
            ("TMPDIR", "changes where it finds or writes files, settings or programs"),
            ("GIT_TRACE_PACKET", "changes where it finds or writes files, settings or programs"),
            ("UV_CACHE_DIR", "changes where it finds or writes files, settings or programs"),
            // Moved here from the plain list
            ("TERM", "changes how it talks to the terminal"),
            ("CI", "makes it act as in automation, with fewer questions"),
            ("DEBUG", "makes it print debugging output, which may include your key"),
            ("GIT_CONFIG", "changes where it finds or writes files, settings or programs"),
        ];
        let unknown = ["MY_TOOL_SETTING", "GEMINI_SANDBOX", "XYZ"];
        // TERM, CI, DEBUG and GIT_CONFIG moved from the plain list to the flagged rows
        let plain = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY", "GEMINI_MODEL", "ANTHROPIC_MODEL", "AWS_REGION",
            "GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_LOCATION", "NO_COLOR", "FORCE_COLOR", "CLICOLOR_FORCE", "COLORTERM", "LANG", "LC_ALL",
            "lc_ctype", "TZ", "COLUMNS"]; // was also "CI", "DEBUG", "GIT_CONFIG" (and "TERM" above): flagged now
        let mut env = serde_json::Map::new();
        for (n, _) in flagged {
            env.insert(n.to_string(), json!("v"));
        }
        for n in unknown.iter().chain(plain.iter()) {
            env.insert(n.to_string(), json!("v"));
        }
        // more names than one entry holds: three entries
        let names: Vec<(String, Value)> = env.into_iter().collect();
        let mut rows = Vec::new();
        for (i, part) in names.chunks(MAX_ENV).enumerate() {
            let (a, r) = one(json!({"id": format!("a{i}"), "name": format!("A{i}"), "command": "a", "env": part.iter().cloned().collect::<serde_json::Map<_, _>>()}));
            assert!(r.is_empty(), "{r:?}");
            rows.extend(a[0].env_rows());
        }
        let flag_of = |n: &str| rows.iter().find(|r| r.0 == n).unwrap_or_else(|| panic!("{n}")).2;
        for (n, words) in flagged {
            assert_eq!(flag_of(n), Some(*words), "{n}");
        }
        for n in unknown {
            assert_eq!(flag_of(n), Some(UNKNOWN_ENV), "{n}");
        }
        for n in plain {
            assert_eq!(flag_of(n), None, "{n}");
        }
    }

    /// A name that matches two tiers gets the stricter one: refused, then
    /// flagged, then plain.
    #[test]
    fn a_name_in_two_tiers_gets_the_stricter_one() {
        // refused and flagged, refused and plain, all three: the entry is rejected
        for n in ["CARGO_HTTP_PROXY", "PIP_API_KEY", "CARGO_MODEL", "npm_config_https_proxy", "CARGO_HTTPS_PROXY_API_KEY"] {
            let (a, r) = one(json!({"id": "a", "name": "A", "command": "a", "env": {n: "x"}}));
            assert!(a.is_empty() && r.len() == 1, "{n}");
        }
        // flagged and plain: flagged
        let (a, r) = one(json!({"id": "a", "name": "A", "command": "a", "env": {"UV_PROJECT": "x", "UV_API_KEY": "x", "CCACHE_MODEL": "x", "GIT_TRACE_MODEL": "x"}}));
        assert!(r.is_empty(), "{r:?}");
        for (n, _, words) in a[0].env_rows() {
            assert_eq!(words, Some("changes where it finds or writes files, settings or programs"), "{n}");
        }
        // a definition built by hand: a refused name is never shown as plain or flagged
        let mut h = a[0].clone();
        h.env = vec![("CARGO_HTTP_PROXY".into(), "x".into()), ("PIP_API_KEY".into(), "x".into())];
        for (n, _, words) in h.env_rows() {
            assert_eq!(words, Some(REFUSED_ENV), "{n}");
        }
    }

    /// The tier moves, the locale rule and the exact plain names.
    #[test]
    fn the_tier_moves() {
        for (n, v) in [("IFS", "zq7canary-a"), ("ifs", "zq7canary-b"), ("LANG", "/tmp/x"), ("LC_ALL", "..\\x"), ("language", "en/../../tmp"), ("LC_CTYPE", "C/x")] {
            let (a, r) = one(json!({"id": "a", "name": "A", "command": "a", "env": {n: v}}));
            assert!(a.is_empty() && r.len() == 1, "{n}");
            assert!(r[0].reason.contains(n) && !r[0].reason.contains(v), "{:?}", r[0].reason);
        }
        let (a, r) = one(json!({"id": "a", "name": "A", "command": "a",
            "env": {"LANG": "en_US.UTF-8", "LC_ALL": "C", "LANGUAGE": "de:en", "TZ": "/usr/share/zoneinfo/UTC", "COLUMNS": "80", "MALLOC_CONF": "x",
                "SPRING_CONFIG_LOCATION": "x", "COMPOSE_PROJECT_NAME": "x", "MY_REGION": "x", "AWS_DEFAULT_REGION": "x", "CLOUD_ML_REGION": "x",
                "GOOGLE_CLOUD_REGION": "x", "ANTHROPIC_VERTEX_PROJECT_ID": "x", "GCLOUD_PROJECT": "x", "UV_THREADPOOL_SIZE": "4"}}));
        assert!(r.is_empty(), "{r:?}");
        let rows = a[0].env_rows();
        let words = |n: &str| rows.iter().find(|r| r.0 == n).unwrap().2;
        for n in ["LANG", "LC_ALL", "LANGUAGE", "TZ", "COLUMNS", "AWS_DEFAULT_REGION", "CLOUD_ML_REGION", "GOOGLE_CLOUD_REGION",
            "ANTHROPIC_VERTEX_PROJECT_ID", "GCLOUD_PROJECT", "UV_THREADPOOL_SIZE"]
        {
            assert_eq!(words(n), None, "{n}");
        }
        assert_eq!(words("MALLOC_CONF"), Some("changes where it finds or writes files, settings or programs"));
        for n in ["SPRING_CONFIG_LOCATION", "COMPOSE_PROJECT_NAME", "MY_REGION"] {
            assert_eq!(words(n), Some(UNKNOWN_ENV), "{n}");
        }
    }

    /// Provenance words are whole words.
    #[test]
    fn provenance_words_are_whole_words() {
        let try_name = |name: &str| parse(Some(&json!([{"id": "x", "name": name, "command": "x"}])), &[]);
        for name in ["Native", "Claude native", "ClaudeNative", "Native Codex", "Officially Codex", "Open AI Agent", "Built-in", "Built in",
            "0penAI", "OpenAIAgent", "Off icial", "Officials", "My Vault", "Gemini (verified)", "FerrumBot", "Na-tive"]
        {
            let (a, r) = try_name(name);
            assert!(a.is_empty() && r.len() == 1, "{name:?} was accepted");
        }
        for name in ["Alternative Agent", "Imaginative", "Innovative", "Nativescript", "Vaulted", "Unofficial Helper", "Openair",
            "Claudenative", "Vaultage"]
        {
            let (a, r) = try_name(name);
            assert!(r.is_empty() && a.len() == 1, "{name:?}: {r:?}");
        }
        // an invisible character does not split a word
        assert!(!passes_for_reserved("Na\u{200B}tive", &[], false));
    }

    /// Vendor words refuse a terminal agent, not a custom ACP agent.
    #[test]
    fn vendor_words_are_for_terminal_agents_only() {
        for name in ["OpenAI Agent", "Anthropic proxy"] {
            assert!(!passes_for_reserved(name, &[], true), "{name}");
            assert!(passes_for_reserved(name, &[], false), "{name}");
            assert!(parse(Some(&json!([{"id": "x", "name": name, "command": "x"}])), &[]).0.is_empty(), "{name}");
        }
        // Ferrum's own words refuse both kinds
        for name in ["Official Helper", "Vault", "Ferrum Bot", "Native Claude"] {
            assert!(!passes_for_reserved(name, &[], false), "{name}");
        }
    }

    /// A run of capitals followed by lower-case letters is cut before AND after
    /// its last capital, so a word that ends the run is still a whole word.
    #[test]
    fn a_word_that_ends_a_run_of_capitals_is_a_whole_word() {
        for name in ["OFFICIALcodex", "VAULTkeeper", "OpenAIAgent"] {
            assert!(!passes_for_reserved(name, &[], false) || name == "OpenAIAgent", "{name}");
            assert!(!passes_for_reserved(name, &[], true), "{name}");
        }
        assert!(!passes_for_reserved("ANTHROPICbot", &[], true), "a terminal agent");
        assert!(passes_for_reserved("ANTHROPICbot", &[], false), "a custom agent: vendor words do not refuse it");
        for name in ["Alternative", "Vaulted", "Nativescript", "Openair"] {
            assert!(passes_for_reserved(name, &[], true), "{name}");
        }
    }
}
