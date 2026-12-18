//! Path rules of a key: which paths under its base may be read without a card, which always
//! ask and which are refused.
//!
//! A rule is `method + path pattern -> allow | ask | block`. One request can match several
//! rules; the strongest decision wins (block, then ask, then allow), so the order of the list
//! never matters. A key with no rules is not touched by anything here.
//!
//! The two kinds of rule are matched differently, each erring to the safe side:
//!
//! * an `allow` rule matches NARROWLY: literal segments byte for byte, and a wildcard only a
//!   plain segment (letters, digits, `-`, `_`, `.`). A path spelled in any other way matches
//!   no `allow` rule, and a read that no rule allows asks;
//! * an `ask` or `block` rule matches WIDELY: also the path with its escapes decoded, its
//!   `;parameters` and trailing `/` dropped and its letters without case, a segment followed
//!   by an extension or by anything that is not a letter or a digit, a number with zeros in
//!   front, a name in another format, an encoded slash read as a separator, and every path
//!   under its own. One that names a read method covers every request that only reads.
//!
//! The path is the request's path under the key's base, without the query, as it will be sent.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::url;

/// The most rules one key may have.
pub const MAX_RULES: usize = 64;
/// The longest pattern, in bytes.
pub const MAX_PATTERN: usize = 512;
/// The methods a rule may name (besides `*`, any method): the ones Ferrum sends.
pub const METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];

/// What a rule decides for the requests it matches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Then {
    /// The read may run without a card (when the key's reads setting or the folder's grant
    /// would let it run too: a rule never loosens anything).
    Allow,
    /// The request waits for the user's card, whatever the reads setting or a grant says.
    Ask,
    /// The request is refused: nothing is sent and no card is shown.
    Block,
    /// A decision this Ferrum does not know (a file of another version). Kept as written; a
    /// key holding one asks for every read.
    #[serde(untagged)]
    Other(String),
}

/// One rule of a key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathRule {
    /// One of [`METHODS`], or `*` for any.
    pub method: String,
    /// The pattern, relative to the key's base: it starts with `/`; a segment is literal text,
    /// exactly `*` (one segment) or, as the last segment only, exactly `**` (the rest).
    pub path: String,
    pub then: Then,
    /// Members this Ferrum does not know, kept on rewrite. A rule that has any is not applied
    /// (it may narrow the rule in a way this Ferrum cannot follow): the key asks for every read.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl PathRule {
    pub fn new(method: &str, path: &str, then: Then) -> PathRule {
        PathRule { method: method.to_string(), path: path.to_string(), then, extra: Map::new() }
    }

    /// A rule that matches no request and is not one a user can save: a key holding it has
    /// rules, none of them allows anything, so every read of it asks. It stands for rules the
    /// confirmed settings no longer hold.
    pub fn matches_nothing() -> PathRule {
        PathRule::new("", "", Then::Ask)
    }
}

/// Is `rule` one Ferrum saves and applies? The error is one sentence for the form.
pub fn check_rule(rule: &PathRule) -> Result<(), String> {
    if rule.method != "*" && !METHODS.contains(&rule.method.as_str()) {
        return Err("a path rule's method must be GET, HEAD, POST, PUT, PATCH, DELETE or * (any)".into());
    }
    if matches!(rule.then, Then::Other(_)) {
        return Err("a path rule's decision must be allow, ask or block".into());
    }
    if !rule.extra.is_empty() {
        return Err("a path rule has a member this version of Ferrum does not know".into());
    }
    let p = rule.path.as_str();
    if !p.starts_with('/') || p.len() > MAX_PATTERN {
        return Err(format!("a path rule's pattern must start with / and be at most {MAX_PATTERN} bytes"));
    }
    let segs: Vec<&str> = p[1..].split('/').collect();
    let last = segs.len() - 1;
    for (n, seg) in segs.iter().enumerate() {
        let ok = match *seg {
            "*" => true,
            "**" => n == last,
            s => !s.contains('*'),
        };
        if !ok {
            return Err("in a path rule, * stands for one whole segment and ** only for the rest of the path (like /customers/* or /v1/**)".into());
        }
    }
    // The literal segments are held to the rules of a request's path: the same characters, no
    // empty, `.` or `..` segment, no escape a request may not carry. (An encoded slash is
    // accepted here whatever the key's switch: with the switch off no request carries one.)
    let probe: String = segs.iter().map(|s| if s.contains('*') { "/x".to_string() } else { format!("/{s}") }).collect();
    url::check_path(&probe, true).map_err(|e| format!("a path rule's pattern is not a path: {}", e.reason()))
}

/// Every rule passes [`check_rule`] and the list is within [`MAX_RULES`].
pub fn check_rules(rules: &[PathRule]) -> Result<(), String> {
    if rules.len() > MAX_RULES {
        return Err(format!("at most {MAX_RULES} path rules for one key (this one has {})", rules.len()));
    }
    rules.iter().try_for_each(check_rule)
}

/// What a key's rules say about one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The key has no rules: nothing changes for it.
    NoRules,
    /// A `block` rule matches: refused, nothing sent, no card.
    Block,
    /// An `ask` rule matches (and no `block`): a card.
    Ask,
    /// The key has rules and none matches: a read asks.
    NoMatch,
    /// An `allow` rule matches narrowly and no `ask` or `block` rule matches widely.
    Allow,
}

/// The rules' answer for the request `method` `path` (the path under the key's base, without
/// the query, as sent).
///
/// An `allow` rule is for the method it names (or `*`). An `ask` or `block` rule is read more
/// widely: one that names `GET` or `HEAD` covers every request that only reads (`read`: a
/// `GET`, a `HEAD`, a `POST` the key counts as a read), whatever its method; and when the
/// method the service will act on is not known from the request line (`any_method`: a
/// method-override header or parameter), it matches whatever method it names.
///
/// A list that fails [`check_rules`] (a sealed copy written by another version) allows
/// nothing: its sound `block` and `ask` rules still apply, every other read asks.
pub fn verdict(rules: &[PathRule], method: &str, path: &str, read: bool, any_method: bool) -> Verdict {
    if rules.is_empty() {
        return Verdict::NoRules;
    }
    let sound = check_rules(rules).is_ok();
    let mut wide: Option<Wide> = None;
    let mut best = Verdict::NoMatch;
    for r in rules.iter().filter(|r| check_rule(r).is_ok()) {
        let named = r.method == "*" || r.method == method;
        match r.then {
            Then::Block | Then::Ask => {
                let reads = read && matches!(r.method.as_str(), "GET" | "HEAD");
                if (named || reads || any_method) && wide.get_or_insert_with(|| Wide::of(path)).matches(&r.path) {
                    if r.then == Then::Block {
                        return Verdict::Block;
                    }
                    best = Verdict::Ask;
                }
            }
            Then::Allow => {
                if sound && named && best == Verdict::NoMatch && matches_narrowly(&r.path, path) {
                    best = Verdict::Allow;
                }
            }
            Then::Other(_) => {}
        }
    }
    best
}

/// Does a read run without a card? `today`: the key's reads setting or the folder's grant
/// lets it run (and the environment is not protected). A rule's `allow` is needed when the key
/// has rules, and is never enough on its own.
pub fn read_runs(today: bool, verdict: Verdict) -> bool {
    today && matches!(verdict, Verdict::NoRules | Verdict::Allow)
}

/// The `allow` rules of a list an agent may be told (so it can stay on them); none when the
/// list is not sound (then nothing is allowed).
pub fn allowed(rules: &[PathRule]) -> Vec<&PathRule> {
    if check_rules(rules).is_err() {
        return Vec::new();
    }
    rules.iter().filter(|r| r.then == Then::Allow).collect()
}

/// Is `seg` a record's number or id: ASCII digits only, or a UUID (8-4-4-4-12 hex digits)?
fn is_id(seg: &str) -> bool {
    let b = seg.as_bytes();
    if !b.is_empty() && b.iter().all(u8::is_ascii_digit) {
        return true;
    }
    b.len() == 36 && b.iter().enumerate().all(|(n, c)| if matches!(n, 8 | 13 | 18 | 23) { *c == b'-' } else { c.is_ascii_hexdigit() })
}

/// The most segments of an offered pattern that become wildcards.
const MAX_OFFERED_WILDCARDS: usize = 2;

/// The `allow` rule a card may offer to add for the read `method` `path` (the path under the
/// key's base, without the query, as sent) that none of `rules` allows. None when there is
/// nothing safe to offer:
///
/// * the key has no rules yet (a first rule changes what every other read of the key does, so
///   it is made in the key's form), its list is not sound, or it is full;
/// * the method is not `GET` or `HEAD`;
/// * a segment of the path is not plain ([`is_plain`]);
/// * an `ask` or `block` rule of the key covers the path;
/// * a rule of this method and pattern is in the list already.
///
/// The pattern is the path itself with at most two wildcards: a segment that is a number or a
/// UUID becomes `*`, the first two of them from the left; every other segment stays as it was
/// sent, and so does the first segment whatever it is (it says which part of the service the
/// rule is for). Nothing else of the request shapes it. A pattern whose wildcard would cover a
/// path an `ask` or `block` rule of the key names ([`allow_covers`]) is not offered: the path
/// is offered as it was sent instead.
pub fn suggest(rules: &[PathRule], method: &str, path: &str) -> Option<PathRule> {
    if rules.is_empty() || rules.len() >= MAX_RULES || check_rules(rules).is_err() {
        return None;
    }
    if !matches!(method, "GET" | "HEAD") || !path.starts_with('/') {
        return None;
    }
    let segs = segments(path);
    if !segs.iter().all(|s| is_plain(s)) {
        return None;
    }
    // the rules that ask or block and have a say about a read of this method
    let guards: Vec<&PathRule> = rules.iter().filter(|r| matches!(r.then, Then::Ask | Then::Block)).collect();
    if guards.iter().any(|r| (r.method == "*" || matches!(r.method.as_str(), "GET" | "HEAD")) && matches_widely(&r.path, path)) {
        return None;
    }
    let mut wildcards = 0;
    let mut pattern = String::with_capacity(path.len());
    for (n, s) in segs.iter().enumerate() {
        pattern.push('/');
        if n > 0 && wildcards < MAX_OFFERED_WILDCARDS && is_id(s) {
            wildcards += 1;
            pattern.push('*');
        } else {
            pattern.push_str(s);
        }
    }
    let offered = |pattern: &str| -> Option<PathRule> {
        let rule = PathRule::new(method, pattern, Then::Allow);
        if check_rule(&rule).is_err() || !matches_narrowly(&rule.path, path) || guards.iter().any(|r| allow_covers(&rule, r)) {
            return None;
        }
        Some(rule)
    };
    let rule = offered(&pattern).or_else(|| if wildcards > 0 { offered(path) } else { None })?;
    if rules.iter().any(|r| r.method == rule.method && r.path == rule.path) {
        return None;
    }
    Some(rule)
}

/// Do the requests of the `allow` rule `a` and of the `ask` or `block` rule `r` meet in a
/// method? A rule that names `GET` or `HEAD` and asks or blocks covers every read.
fn methods_meet(a: &PathRule, r: &PathRule) -> bool {
    a.method == "*" || r.method == "*" || a.method == r.method || (matches!(r.method.as_str(), "GET" | "HEAD") && matches!(a.method.as_str(), "GET" | "HEAD" | "POST"))
}

/// Does a wildcard of the `allow` rule `a` cover a path the `ask` or `block` rule `r` names:
/// is there a path both match (by [`matches_narrowly`] and [`matches_widely`]) in which a
/// name `r` spells out sits where `a` has `*` or `**`? Another spelling of that name, one the
/// wide matching does not know, would then match `a` alone and run without a card. False for
/// rules that do not meet in a method, and for a rule that fails [`check_rule`].
pub fn allow_covers(a: &PathRule, r: &PathRule) -> bool {
    if a.then != Then::Allow || !matches!(r.then, Then::Ask | Then::Block) {
        return false;
    }
    if !methods_meet(a, r) || check_rule(a).is_err() || check_rule(r).is_err() {
        return false;
    }
    let (asegs, mut rsegs) = (segments(&a.path), segments(&r.path));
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
    named_under_wildcard && matches_narrowly(&a.path, &sample) && matches_widely(&r.path, &sample)
}

// ------------------------------------------------------------------------------- matching

/// How one kind of pattern reads its segments.
pub(crate) struct Shape<'a> {
    /// What a `*` segment matches.
    pub one: &'a dyn Fn(&str) -> bool,
    /// A literal pattern segment against a path segment.
    pub literal: &'a dyn Fn(&str, &str) -> bool,
    /// A last segment `**` stands for the rest of the path, of at least this many segments
    /// (each matched as `*`). None: `**` has no meaning of its own.
    pub rest: Option<usize>,
}

/// The one segment matcher behind every pattern: `pattern` and `path` split at `/`.
pub(crate) fn segments_match(pattern: &[&str], path: &[&str], shape: &Shape) -> bool {
    let (head, rest) = match (shape.rest, pattern.split_last()) {
        (Some(min), Some((&"**", head))) => (head, Some(min)),
        _ => (pattern, None),
    };
    let fits = match rest {
        Some(min) => path.len() >= head.len() + min,
        None => path.len() == head.len(),
    };
    fits && head.iter().zip(path).all(|(a, b)| if *a == "*" { (shape.one)(b) } else { (shape.literal)(a, b) }) && path[head.len()..].iter().all(|b| (shape.one)(b))
}

/// A `POST` path that only reads: segments compared exactly, `*` one non-empty segment.
pub(crate) fn read_post_matches(pattern: &str, path: &str) -> bool {
    let p: Vec<&str> = pattern.trim_start_matches('/').split('/').collect();
    let s: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    segments_match(&p, &s, &Shape { one: &|b| !b.is_empty(), literal: &|a, b| a == b, rest: None })
}

/// The segments of a path or pattern that starts with `/`.
fn segments(path: &str) -> Vec<&str> {
    path.strip_prefix('/').unwrap_or(path).split('/').collect()
}

/// A segment a wildcard of an `allow` rule may stand for: letters, digits, `-`, `_` and `.`,
/// at least one, and not dots only.
pub fn is_plain(seg: &str) -> bool {
    !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) && seg.bytes().any(|b| b != b'.')
}

/// An `allow` pattern against a path: literal segments byte for byte, `*` one plain segment,
/// a last `**` one or more plain segments. A path ending in `/` matches only a pattern spelled
/// with it.
pub fn matches_narrowly(pattern: &str, path: &str) -> bool {
    if !pattern.starts_with('/') || !path.starts_with('/') {
        return false;
    }
    segments_match(&segments(pattern), &segments(path), &Shape { one: &is_plain, literal: &|a, b| a == b, rest: Some(1) })
}

/// An `ask` or `block` pattern against a path, in every reading of the path (see [`Wide`]).
pub fn matches_widely(pattern: &str, path: &str) -> bool {
    Wide::of(path).matches(pattern)
}

fn hex_val(b: Option<&u8>) -> Option<u8> {
    match *b? {
        c @ b'0'..=b'9' => Some(c - b'0'),
        c @ b'a'..=b'f' => Some(c - b'a' + 10),
        c @ b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// One segment folded: its `;parameters` dropped, the escapes of letters, digits and `-._~`
/// decoded, every other escape kept (in lower case), ASCII letters in lower case.
fn fold(seg: &str) -> String {
    let b = seg.split(';').next().unwrap_or("").as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (hex_val(b.get(i + 1)), hex_val(b.get(i + 2)))
        {
            let v = h * 16 + l;
            if v.is_ascii_alphanumeric() || matches!(v, b'-' | b'.' | b'_' | b'~') {
                out.push(v.to_ascii_lowercase());
            } else {
                out.extend([b'%', b[i + 1].to_ascii_lowercase(), b[i + 2].to_ascii_lowercase()]);
            }
            i += 3;
            continue;
        }
        out.push(b[i].to_ascii_lowercase());
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Folded segments, without one trailing empty segment (a trailing `/`).
fn folded(segs: &[&str], pattern: bool) -> Vec<String> {
    let mut v: Vec<String> = segs.iter().map(|s| if pattern && (*s == "*" || *s == "**") { s.to_string() } else { fold(s) }).collect();
    if v.len() > 1 && v.last().is_some_and(String::is_empty) {
        v.pop();
    }
    v
}

/// A request's path in the readings an `ask` or `block` rule is compared with, built once
/// per request: as sent; folded (see [`fold`]); and folded with every encoded slash read as
/// a separator (what a service that decodes it sees).
pub struct Wide<'a> {
    exact: Vec<&'a str>,
    folded: Vec<String>,
    split: Option<Vec<String>>,
}

/// Does the literal segment `a` of an `ask` or `block` rule cover the path segment `b`? A
/// service may read more than one spelling as the same name, so the literal also covers:
///
/// * itself followed by anything that does not start with a letter or a digit (`export`:
///   `export.json`, `export-x`, `export_0`, `export%20`; not `exports`), and a segment that
///   still holds an escape and starts with it;
/// * when it is a number, the same number with zeros in front and anything but a digit
///   behind (`1`: `01`, `0001`, `1abc`, `1e0`; not `10`, `011`);
/// * when it has an extension, its stem (the text before the first `.`) read the same two
///   ways (`export.csv`: `export`, `export.json`; not `exports.csv`). A name that starts
///   with a `.` has no stem.
fn literal_covers(a: &str, b: &str) -> bool {
    stem_covers(a, b) || a.split_once('.').is_some_and(|(stem, _)| !stem.is_empty() && stem_covers(stem, b))
}

fn stem_covers(a: &str, b: &str) -> bool {
    if b.strip_prefix(a).is_some_and(|tail| !tail.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric) || b.contains('%')) {
        return true;
    }
    if a.is_empty() || !a.bytes().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let digits = b.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && b[..digits].trim_start_matches('0') == a.trim_start_matches('0')
}

impl<'a> Wide<'a> {
    pub fn of(path: &'a str) -> Wide<'a> {
        let exact = segments(path);
        let folded = folded(&exact, false);
        let split = folded.iter().any(|s| s.contains("%2f")).then(|| {
            let mut v: Vec<String> = folded.iter().flat_map(|s| s.split("%2f")).map(str::to_string).collect();
            if v.len() > 1 && v.last().is_some_and(String::is_empty) {
                v.pop();
            }
            v
        });
        Wide { exact, folded, split }
    }

    /// Does the `ask` or `block` pattern match any reading? A literal segment also matches
    /// the lenient spellings of it (see `literal_covers`); `*` matches any one segment. The pattern covers everything under its path too, as if it ended in `**`
    /// (`/reports/export` matches `/reports/export/2024`, and not `/reports/exports`).
    pub fn matches(&self, pattern: &str) -> bool {
        let literal = |a: &str, b: &str| literal_covers(a, b);
        let shape = Shape { one: &|_| true, literal: &literal, rest: Some(0) };
        let mut p = segments(pattern);
        if p.last() == Some(&"") {
            p.pop();
        }
        if p.last() != Some(&"**") {
            p.push("**");
        }
        let exact_shape = Shape { one: &|b| !b.is_empty(), literal: &literal, rest: Some(0) };
        if segments_match(&p, &self.exact, &exact_shape) {
            return true;
        }
        let pf = folded(&p, true);
        let pf: Vec<&str> = pf.iter().map(String::as_str).collect();
        let as_refs = |v: &[String]| -> bool {
            let s: Vec<&str> = v.iter().map(String::as_str).collect();
            segments_match(&pf, &s, &shape)
        };
        as_refs(&self.folded) || self.split.as_deref().is_some_and(as_refs)
    }
}
