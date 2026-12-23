//! The request card of a Vault `fetch`: the
//! card the runtime parks for a call that needs the user ([`card_of`]), and the one place that
//! sends the user's decision to the vault service ([`on_connection_answered`]).
//!
//! * **Only the user's click decides.** `Command::HubDecide` is built here and nowhere else
//!   in the app, from `RuntimeEvent::ConnectionAnswered` alone: the runtime emits it only from
//!   `answer_connection`, which `agent::answer` calls for the card the user answered (the
//!   chat view's input guard and deliberate focus move in front of it). The call it names is
//!   the one the app stored when it parked that card, never anything the agent sent. No MCP
//!   message, notification, keybinding or command argument reaches this.
//! * **Everything from the agent is shown revealed.** Every string of the card's facts passes
//!   `reveal_text` (single-line fields also have their line breaks and tabs made visible);
//!   body lines are cut at [`LINE_CHARS`] characters with a fact saying what was not shown.
//! * **No answer after the agent gave up.** An allow on a call older than Claude Code's
//!   `TOOL_TIMEOUT_MS` (counted from when the runtime received it, before any time Pause held
//!   it, compared at the click: no timer) sends nothing: the call is answered `cancelled` and dropped in the service.

use crate::agent::CardId;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, OpenOptions, Workbench};
use ferrum_agent::bridge::claude::hub::TOOL_TIMEOUT_MS;
use ferrum_agent::policy::{reveal, reveal_text};
use ferrum_agent::runtime::{Choice, ConnectionCard, McpReqId, PromptId};
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene, TextStyle};
use ferrum_vault::service::{CardDecision, CardFacts, Command, Failure, HubReply, Outcome, PathRuleAsk};
use std::time::Duration;

/// The start of the fact that names the headers a request of the local address left out.
pub const NOT_SENT_FACT: &str = "Not sent: ";

/// Characters of one body line on the card; the rest is counted in a fact.
pub const LINE_CHARS: usize = 600;

/// Characters of the agent's reason on the card; the rest is counted in a fact.
pub const REASON_CHARS: usize = 300;

/// What an ended card says after a stale approval.
pub const STOPPED_WAITING: &str = "The agent stopped waiting";

/// The fact of a body that is not UTF-8 text.
pub const NOT_TEXT: &str = "The body is not text: its content is not shown";

/// The warning of every card of a key set up from an agent's proposal until one request of it
/// was sent: warning colour, on a line of its own above the buttons.
/// `{host}` is the host of the card's own URL, the one the request goes to. It says what Ferrum
/// recorded, never that the key was not used: a request allowed and answered whose mark could
/// not be written leaves the mark unused too.
pub const PROPOSED_FIRST: &str = "Your key goes to {host}. Proposed by {agent} on {date}; Ferrum has not recorded a use of this key yet.";
/// [`PROPOSED_FIRST`] for a mark whose agent or date Ferrum does not know (never its text).
pub const PROPOSED_FIRST_UNKNOWN: &str = "Your key goes to {host}. Proposed by an agent; Ferrum has not recorded a use of this key yet.";
/// The plain fact of a card of a proposed key once one request of it was sent.
pub const PROPOSED_FACT: &str = "Set up from {agent}'s proposal on {date}";
/// [`PROPOSED_FACT`] for a mark whose agent or date Ferrum does not know.
pub const PROPOSED_FACT_UNKNOWN: &str = "Set up from an agent's proposal";

/// Why a read asks although the key's reads setting or the folder would let it run: none of
/// the key's path rules allows it.
pub const NO_PATH_RULE: &str = "No path rule allows this read";
/// ... or one of them says ask for this path.
pub const PATH_RULE_ASKS: &str = "A path rule asks for this path";
/// The rule "Always Allow <method> <pattern>" adds, whole (the button may be narrower than it).
pub const ADDS_PATH_RULE: &str = "Always Allow adds this path rule to {key}: allow {method} {pattern}";
/// Before the key's name in it when the key has more than one environment, more than one
/// project, or both: a key's rules are for all of them.
pub const EVERY_ENVIRONMENT: &str = "every environment of ";
pub const EVERY_PROJECT: &str = "every project of ";
pub const EVERY_ENVIRONMENT_AND_PROJECT: &str = "every environment and project of ";
/// Under it when the pattern holds a `*`.
pub const ALSO_ALLOWS: &str = "Also allows every other path of this shape.";

/// The host of `url` as the request goes to it (with its port when the URL names one): what
/// follows the scheme up to the path, the query or the fragment, without user info. Whole,
/// never cut.
pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    authority.rsplit_once('@').map_or(authority, |(_, h)| h)
}

/// The card's line of a proposal mark: the warning while the
/// key was never used, the plain fact after. Only Ferrum's words, the agent's kind and a date
/// that is `YYYY-MM-DD` are used: a mark Ferrum does not know says "an agent", never its text.
fn proposed_line(p: &ferrum_vault::model::Proposed, url: &str) -> String {
    let known = p.agent.label().zip(p.date());
    if p.used {
        return match known {
            Some((agent, date)) => PROPOSED_FACT.replace("{agent}", agent).replace("{date}", date),
            None => PROPOSED_FACT_UNKNOWN.to_string(),
        };
    }
    let host = one_line(host_of(url));
    match known {
        Some((agent, date)) => PROPOSED_FIRST.replace("{agent}", agent).replace("{date}", date).replace("{host}", &host),
        None => PROPOSED_FIRST_UNKNOWN.replace("{host}", &host),
    }
}

/// `s` revealed on one line: `reveal_text`, then its line breaks and tabs made visible too.
pub fn one_line(s: &str) -> String {
    reveal_text(s).chars().map(|c| if c == '\n' || c == '\t' { reveal(c.encode_utf8(&mut [0; 4])) } else { c.to_string() }).collect()
}

/// The agent's reason on one line (revealed, its line breaks and tabs made visible: it never
/// draws a line of its own), cut at [`REASON_CHARS`]; and the characters cut.
fn reason_of(r: &str) -> (String, usize) {
    let shown = one_line(r);
    let n = shown.chars().count();
    if n <= REASON_CHARS {
        return (shown, 0);
    }
    (shown.chars().take(REASON_CHARS).collect(), n - REASON_CHARS)
}

/// `n` with a space between thousands ("48 211").
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// The body's lines, each revealed and cut at [`LINE_CHARS`], and the fact about the cut ones.
fn body_lines(body: &str) -> (Vec<String>, Option<String>) {
    let (mut long, mut hidden) = (0usize, 0usize);
    let lines = body
        .split('\n')
        .map(|l| {
            let shown = reveal_text(l);
            let n = shown.chars().count();
            if n <= LINE_CHARS {
                return shown;
            }
            long += 1;
            hidden += n - LINE_CHARS;
            shown.chars().take(LINE_CHARS).collect()
        })
        .collect();
    let fact = (long > 0).then(|| {
        let lines = if long == 1 { "1 line".to_string() } else { format!("{} lines", thousands(long)) };
        let chars = if hidden == 1 { "1 character".to_string() } else { format!("{} characters", thousands(hidden)) };
        format!("{lines} longer than {} characters, {chars} not shown", thousands(LINE_CHARS))
    });
    (lines, fact)
}

/// The card of `facts`. Every agent-sourced string (the reason, the URL's
/// path and query, header names and values, body lines) through `reveal_text`, and every other
/// fact the service gave too; body lines cut at 600 characters with a fact ("3 lines longer
/// than 600 characters, 48 211 characters not shown"); facts, the dangerous one first:
/// "Deletes", "Protected environment: <env>", the auth fact, "<n> bytes", "Treated as a read by
/// this template's rule". `typed_env` is Some(env) only for a protected write; the reads grant
/// only when the service offers it, its label saying it covers every project of the template's
/// environment in this folder that there is now. The agent's reason is one labelled quote on one line, cut at
/// [`REASON_CHARS`] with a fact; a body that is not text is counted and said not shown.
pub fn card_of(facts: &CardFacts, agent_name: &str, rpc_id: &str) -> ConnectionCard {
    let env = one_line(&facts.environment);
    let (body, cut) = match &facts.body {
        Some(b) => body_lines(b),
        None => (Vec::new(), None),
    };
    let mut shown = Vec::new();
    // a spent budget first: it is why this card asks
    if let Some(b) = &facts.budget {
        shown.push(budget_fact(&facts.template, b));
    }
    if facts.deletes {
        shown.push("Deletes".to_string());
    }
    if facts.protected {
        shown.push(format!("Protected environment: {env}"));
    }
    // why a read asks although reads are allowed in this folder
    if facts.added_after_grant {
        shown.push(ADDED_AFTER_GRANT.to_string());
    }
    // why a read asks although reads are allowed: the key's path rules
    match facts.path_rule {
        Some(PathRuleAsk::NoRuleAllows) => shown.push(NO_PATH_RULE.to_string()),
        Some(PathRuleAsk::RuleAsks) => shown.push(PATH_RULE_ASKS.to_string()),
        None => {}
    }
    // the rule the card offers to add, as the service made it: shown whole, and what else it allows
    let allow_path = facts.allow_path.as_ref().filter(|_| facts.path_rule == Some(PathRuleAsk::NoRuleAllows) && !facts.write && !facts.deletes && !facts.protected && facts.budget.is_none());
    if let Some(o) = allow_path {
        // how far the rule reaches is the service's word (its own count of the key's
        // environments and projects), never read from the files here
        let key = match (o.environments, o.projects) {
            (false, false) => one_line(&facts.template),
            (true, false) => format!("{EVERY_ENVIRONMENT}{}", one_line(&facts.template)),
            (false, true) => format!("{EVERY_PROJECT}{}", one_line(&facts.template)),
            (true, true) => format!("{EVERY_ENVIRONMENT_AND_PROJECT}{}", one_line(&facts.template)),
        };
        shown.push(ADDS_PATH_RULE.replace("{key}", &key).replace("{method}", &one_line(&o.method)).replace("{pattern}", &one_line(&o.pattern)));
        if o.wildcard() {
            shown.push(ALSO_ALLOWS.to_string());
        }
    }
    shown.push(one_line(&facts.auth_fact));
    // a key set up from an agent's proposal: the warning until it was used once (painted above
    // the buttons, `FactPlace::Proposed`), then one plain fact
    if let Some(p) = &facts.proposed {
        shown.push(proposed_line(p, &facts.url));
    }
    // headers of the local address's request left out instead of refused: the user approves what is really sent
    let not_sent = ferrum_vault::endpoint::translate::not_sent(&facts.dropped);
    if !not_sent.is_empty() {
        shown.push(format!("{NOT_SENT_FACT}{}", one_line(&not_sent.join(", "))));
    }
    if facts.body_bytes > 0 || facts.body.is_some() {
        shown.push(if facts.body_bytes == 1 { "1 byte".to_string() } else { format!("{} bytes", thousands(facts.body_bytes)) });
    }
    // bytes the service could not show as text (not UTF-8): counted above, never shown
    if facts.body.is_none() && facts.body_bytes > 0 {
        shown.push(NOT_TEXT.to_string());
    }
    if facts.treated_as_read {
        shown.push("This key's rules count this as a read".to_string());
    }
    shown.extend(cut);
    let reason = facts.reason.as_deref().map(|r| {
        let (quote, hidden) = reason_of(r);
        if hidden > 0 {
            let chars = if hidden == 1 { "1 character".to_string() } else { format!("{} characters", thousands(hidden)) };
            shown.push(format!("The reason is longer than {REASON_CHARS} characters, {chars} not shown"));
        }
        format!("{} says: \u{201c}{quote}\u{201d}", one_line(agent_name))
    });
    let template = one_line(&facts.template);
    // the grant's pattern is `<template>/*/<env>` for a template with projects
    let projects = facts.reference.split('/').count() == 3;
    let reads_grant_label = facts.offer_reads_grant.then(|| {
        if projects {
            // A grant covers the projects there are when it is given
            format!("Always Allow Reads of {template} {env} in This Folder (Every Project Now)")
        } else if env == "default" && facts.single_environment {
            // a key's one unnamed environment is the key itself
            format!("Always Allow Reads of {template} in This Folder")
        } else {
            format!("Always Allow Reads of {template} {env} in This Folder")
        }
    });
    let write = facts.write || facts.deletes;
    ConnectionCard {
        reference: one_line(&facts.reference),
        name: one_line(match facts.reference.split_once('/') {
            Some((key, env)) if facts.single_environment && env == "default" => key,
            _ => &facts.reference,
        }),
        method: one_line(&facts.method),
        url: one_line(&facts.url),
        headers: facts.agent_headers.iter().map(|(k, v)| (one_line(k), one_line(v))).collect(),
        body,
        body_sha256: one_line(&facts.body_sha256),
        body_bytes: facts.body_bytes as u64,
        typed_env: (facts.protected && write).then(|| env.clone()),
        protected: facts.protected,
        write,
        deletes: facts.deletes,
        facts: shown,
        reason,
        reads_grant_label,
        allow_path: allow_path.map(|o| (one_line(&o.method), one_line(&o.pattern))),
        rpc_id: one_line(rpc_id),
        limit: false,
        budget_more: facts.budget.map(|b| b.more),
    }
}

/// The fact of a spent budget: "stripe made 500 calls in the last 24 hours. Its limit is 500."
pub fn budget_fact(template: &str, b: &ferrum_vault::service::Budget) -> String {
    let calls = |n: u32| if n == 1 { "1 call".to_string() } else { format!("{} calls", thousands(n as usize)) };
    format!("{} made {} in the last 24 hours. Its limit is {}.", one_line(template), calls(b.used), calls(b.per_day))
}

/// The 201st-call card: "This turn made `made` requests.
/// Continue?". It holds no request (nothing of the agent's call is on it: the call has not
/// reached the service), no typed field, and its answers are Stop (the default) and "Allow 200
/// More"; the runtime signs it like every card.
pub fn limit_card(made: u32, rpc_id: &str) -> ConnectionCard {
    ConnectionCard {
        reference: String::new(),
        name: String::new(),
        method: String::new(),
        url: String::new(),
        headers: Vec::new(),
        body: Vec::new(),
        body_sha256: String::new(),
        body_bytes: 0,
        typed_env: None,
        protected: false,
        write: false,
        deletes: false,
        facts: vec![format!("This turn made {} requests. Continue?", thousands(made as usize))],
        reason: None,
        reads_grant_label: None,
        allow_path: None,
        rpc_id: one_line(rpc_id),
        limit: true,
        budget_more: None,
    }
}

/// The fact of a read card whose instance was added after the folder's reads grant was given
/// (a grant covers the instances it was given for; "Always Allow Reads"
/// gives it again for every instance there is then).
pub const ADDED_AFTER_GRANT: &str = "This key was added after you allowed reads here.";

/// What an answered limit card says: what the user chose, as a fact (never a button's words).
pub const LIMIT_STOPPED: &str = "Stopped";
pub fn limit_allowed() -> String {
    format!("Allowed {} more calls", super::hub::TURN_LIMIT)
}

// ---------------------------------------------------------------- the card painted

/// Body lines a card shows before Show All (the permission cards' bound).
pub const BODY_LINES: usize = crate::agent::chat::CARD_DIFF_LINES;

/// The most characters the typed-name field holds (a longer paste types nothing).
pub const FIELD_CHARS: usize = 256;

/// What an ended card says (true for what happened, never the button's
/// label when nothing was sent).
pub const DENIED: &str = "Denied";
pub const SENT: &str = "Allowed once and sent";
const SENDING: &str = "Allowed once: sending\u{2026}";
const GRANT: &str = "Reads allowed in this folder";
/// A reads grant the user chose whose request the service has not confirmed sent (the grant
/// may not be stored): it never says reads are allowed.
const ASKED_GRANT: &str = "Asked to allow reads in this folder";
/// A reads grant the service refused, or that never reached it: nothing was stored.
const NOT_GRANTED: &str = "Reads in this folder not allowed";
/// After what became of the request of "Always Allow" of a path: the service added the rule
/// to the key (it stays, whatever became of the request).
pub const PATH_ADDED: &str = "path rule added";
/// ... or it added none (the key's settings changed meanwhile, the rule could not be written,
/// or the decision never reached it).
pub const PATH_NOT_ADDED: &str = "the path rule was not added";
/// ... or the service ended before it said.
pub const PATH_UNKNOWN: &str = "Ferrum could not confirm whether the path rule was added";

/// The ended label of "Always Allow" of a path: `label` (what became of the request) and what
/// became of the rule, as the service's record of the decision said (`added`; None: no record
/// came). With the rule added the request was not allowed "once".
fn with_path_rule(label: &str, added: Option<bool>) -> String {
    match added {
        Some(true) => format!("{}; {PATH_ADDED}", label.strip_prefix("Allowed once").map_or(label.to_string(), |rest| format!("Allowed{rest}"))),
        Some(false) => format!("{label}; {PATH_NOT_ADDED}"),
        None => format!("{label}; {PATH_UNKNOWN}"),
    }
}

/// Body lines a card shows after Show All: every frame wraps and measures only
/// these, however long the body; Open Request shows the rest.
pub const EXPANDED_LINES: usize = 100;

/// The body lines of `c` the card shows.
pub fn shown_lines(c: &ConnectionCard, expanded: bool) -> usize {
    c.body.len().min(if expanded { EXPANDED_LINES } else { BODY_LINES })
}

/// The Ferrum-checked fact of the body lines a card does not show ("28 more lines not
/// shown"; after Show All "50 more lines not shown; use Open Request"): none when every line
/// shows.
pub fn more_lines_fact(c: &ConnectionCard, expanded: bool) -> Option<String> {
    let hidden = c.body.len() - shown_lines(c, expanded);
    let lines = if hidden == 1 { "1 more line not shown".to_string() } else { format!("{} more lines not shown", thousands(hidden)) };
    (hidden > 0).then(|| if expanded { format!("{lines}; use Open Request") } else { lines })
}

/// Where a fact of [`card_of`] is painted: by the body it is about, under the reason's quote,
/// or with the other facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactPlace {
    Body,
    /// The warning of a proposed key not used yet: a line of its own above the buttons.
    Proposed,
    Reason,
    Facts,
}

pub fn fact_place(f: &str) -> FactPlace {
    if f.starts_with("The reason is longer than ") {
        FactPlace::Reason
    } else if f.starts_with(FIRST_HEAD) {
        FactPlace::Proposed
    } else if f == NOT_TEXT || f.contains(&format!(" longer than {} characters, ", thousands(LINE_CHARS))) {
        FactPlace::Body
    } else {
        FactPlace::Facts
    }
}

/// The start of [`PROPOSED_FIRST`] and [`PROPOSED_FIRST_UNKNOWN`], before the host.
const FIRST_HEAD: &str = "Your key goes to ";
/// What follows the host in both.
const FIRST_AFTER_HOST: &str = ". Proposed by ";

/// A fact painted in the danger colour with the warning mark: what changes or deletes data on a
/// protected environment, and everything the card does not show.
fn dangerous(f: &str) -> bool {
    f == "Deletes" || f.starts_with("Protected environment: ") || f.ends_with("not shown") || f.ends_with("not shown; use Open Request")
}

/// The whole request as Open Request shows it: `<METHOD> <url>`, the agent's headers, then a
/// blank line and the body as the service gave it (masked; a `body_text` byte for byte, only a
/// structured `body` pretty-printed); every string
/// revealed (the body keeps its line breaks). The service's request carries no credential.
pub fn request_text(f: &CardFacts) -> String {
    let mut out = format!("{} {}", one_line(&f.method), one_line(&f.url));
    for (k, v) in &f.agent_headers {
        out.push('\n');
        out.push_str(&format!("{}: {}", one_line(k), one_line(v)));
    }
    match &f.body {
        Some(b) => {
            out.push_str("\n\n");
            out.push_str(&reveal_text(b));
        }
        None if f.body_bytes > 0 => out.push_str(&format!("\n\n({NOT_TEXT}: {} bytes)", thousands(f.body_bytes))),
        None => {}
    }
    out
}

/// What [`paint`] drew where. The chat view hit-tests exactly these rects (and paints the
/// answer buttons from `buttons_y` down: they are its focus stops).
#[derive(Clone, Debug, Default)]
pub struct CardHits {
    pub field: Option<Rect>,
    /// Where the answer buttons start.
    pub buttons_y: f32,
    /// The agent's text: the request block and the reason's quote (no click target is there).
    pub block: Rect,
    pub quote: Option<Rect>,
    /// The request line's rows (method, host, the bounded URL) inside the block.
    pub request_line: Rect,
    /// The Ferrum facts as painted: by the body, and the others.
    pub body_facts: Vec<String>,
    pub facts: Vec<String>,
    pub show_all: Option<Rect>,
    pub open_request: Option<Rect>,
}

/// Rows of the request line a card shows before its middle is cut, and after it.
pub const URL_HEAD_ROWS: usize = 3;
pub const URL_TAIL_ROWS: usize = 2;
/// Rows of one header a card shows after its first row when its middle is cut.
pub const HEADER_TAIL_ROWS: usize = 1;
/// The mark painted where rows were cut (Ferrum's fact outside the block says what it means).
const CUT_MARK: &str = "\u{22ef}";

/// `rows` with its middle cut when it has more than `head + tail` rows: the first `head`, a
/// mark row (true), the last `tail`; and the characters cut.
fn cut_middle(rows: Vec<String>, head: usize, tail: usize) -> (Vec<(String, bool)>, usize) {
    if rows.len() <= head + tail + 1 {
        return (rows.into_iter().map(|r| (r, false)).collect(), 0);
    }
    let n = rows.len();
    let cut: usize = rows[head..n - tail].iter().map(|r| r.chars().count()).sum();
    let mut out: Vec<(String, bool)> = rows[..head].iter().cloned().map(|r| (r, false)).collect();
    out.push((CUT_MARK.to_string(), true));
    out.extend(rows[n - tail..].iter().cloned().map(|r| (r, false)));
    (out, cut)
}

/// The fact of a request line whose middle the card does not show.
pub fn url_fact(total: usize, cut: usize) -> String {
    format!("The request line is {} characters; {} in its middle not shown; use Open Request", thousands(total), thousands(cut))
}

/// The fact of headers whose middle the card does not show.
pub fn headers_fact(cut: usize) -> String {
    format!("{} characters of the headers not shown; use Open Request", thousands(cut))
}

/// Display cells of `c` in the code font: wide characters take two.
fn cells(c: char) -> usize {
    if (c as u32) >= 0x2E80 { 2 } else { 1 }
}

/// `s` cut into rows of at most `per_row` cells (an empty line is one empty row).
fn wrap_mono(s: &str, per_row: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut cur = String::new();
    let mut n = 0;
    for c in s.chars() {
        let w = cells(c);
        if n + w > per_row && n > 0 {
            rows.push(std::mem::take(&mut cur));
            n = 0;
        }
        cur.push(c);
        n += w;
    }
    rows.push(cur);
    rows
}

/// `rows` (cut by cells) cut again where a row is wider than `w` as painted: fallback fonts
/// draw some characters wider than a code cell (Hebrew, emoji), and the block clips at its
/// edge, so a row is split by its measured width until nothing runs past.
/// An ASCII row is exactly its cells wide and is not measured.
fn fit_rows(cx: &mut Cx, rows: Vec<String>, size: f32, w: f32) -> Vec<String> {
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        if r.is_ascii() {
            out.push(r);
            continue;
        }
        let mut rest: Vec<char> = r.chars().collect();
        let width = |cx: &mut Cx, c: &[char]| cx.text().shape(&c.iter().collect::<String>(), FontId::MONO, size, Color::WHITE).width();
        loop {
            if rest.len() <= 1 || width(cx, &rest) <= w {
                out.push(rest.iter().collect());
                break;
            }
            let (mut lo, mut hi) = (1usize, rest.len() - 1);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if width(cx, &rest[..mid]) <= w { lo = mid } else { hi = mid - 1 }
            }
            out.push(rest[..lo].iter().collect());
            rest.drain(..lo);
        }
    }
    out
}

/// `text` wrapped to `w` in `font` at `size`: at a space when one fits, else at a character
/// (nothing runs past `w`, so nothing is clipped out of sight).
fn wrap_ui(cx: &mut Cx, text: &str, font: FontId, size: f32, w: f32) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest: Vec<char> = text.chars().collect();
    let width = |cx: &mut Cx, c: &[char]| cx.text().shape(&c.iter().collect::<String>(), font, size, Color::WHITE).width();
    while !rest.is_empty() {
        if width(cx, &rest) <= w {
            out.push(rest.iter().collect());
            break;
        }
        let (mut lo, mut hi) = (1usize, rest.len());
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if width(cx, &rest[..mid]) <= w { lo = mid } else { hi = mid - 1 }
        }
        let n = rest[..lo].iter().rposition(|c| *c == ' ').filter(|p| *p > 0).map_or(lo, |p| p + 1);
        out.push(rest[..n].iter().collect::<String>().trim_end().to_string());
        rest.drain(..n);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// A painted check mark (never a character: agent text cannot draw one).
fn check(scene: &mut Scene, r: Rect, c: Color) {
    let (cx, cy, z) = (r.x + r.w * 0.5, r.y + r.h * 0.5, r.w.min(r.h));
    let lw = (z / 10.0).max(1.2);
    scene.line(Point::new(cx - 0.3 * z, cy + 0.02 * z), Point::new(cx - 0.08 * z, cy + 0.24 * z), lw, c);
    scene.line(Point::new(cx - 0.08 * z, cy + 0.24 * z), Point::new(cx + 0.32 * z, cy - 0.22 * z), lw, c);
}

/// The card's layout, painted when `out` is given: [`height`] and [`paint`] are this one walk,
/// so what is hit-tested is what is painted.
#[allow(clippy::too_many_arguments)]
fn walk(cx: &mut Cx, m: &Metrics, r: Rect, c: &ConnectionCard, typed: &str, focused_field: bool, expanded: bool, mut out: Option<(&mut Scene, &UiTheme)>) -> CardHits {
    if c.limit {
        return walk_limit(cx, m, r, c, out);
    }
    let mut hits = CardHits::default();
    let p = m.px(14.0);
    let x = r.x + p;
    let inner = (r.w - p * 2.0).max(m.px(40.0));
    let mut y = r.y + p;
    // 1. the header: the Brass dot, the question, the "protected" tag
    let fact_fs = m.ui_small + 1.0;
    if let Some((scene, th)) = out.as_mut() {
        let dot = m.px(8.0);
        scene.fill_rounded(Rect::new(x, y + m.px(6.0), dot, dot), dot * 0.5, th.state_warning);
        let tag = c.protected.then(|| cx.text().shape("protected", FontId::UI, m.ui_small, th.state_warning));
        let tag_w = tag.as_ref().map_or(0.0, |t| t.width() + m.px(12.0) + m.px(8.0));
        let tw = (inner - dot - m.px(8.0) - tag_w).max(m.px(20.0));
        let t = crate::view_kit::ellipsize(cx, &format!("Send a request to {}?", c.name), crate::workbench::UI_SEMIBOLD, m.ui, tw, th.text_strong);
        let tx = x + dot + m.px(8.0);
        scene.draw_text_line(&t, Point::new(tx, y), m.px(20.0));
        if let Some(tl) = tag {
            let tr = Rect::new(tx + t.width() + m.px(8.0), y + m.px(1.0), tl.width() + m.px(12.0), m.px(18.0));
            scene.fill_rounded(tr, m.px(4.0), th.surface_chip);
            scene.draw_text_line(&tl, Point::new(tr.x + m.px(6.0), tr.y + m.px(1.0)), m.px(16.0));
        }
    }
    y += m.px(20.0) + m.px(12.0);
    // 2. the block: the request line, the agent's headers, the body's lines (the agent's
    // text: code font on the block's own fill, clipped to it)
    let code = m.px(12.0);
    let lh = m.px(18.0);
    let adv = cx.text().shape("0", FontId::MONO, code, Color::WHITE).width().max(1.0);
    let per_row = (((inner - m.px(20.0)) / adv).floor() as usize).max(8);
    // (a row of characters drawn wider than a cell is cut again by its measured width)
    let shown = shown_lines(c, expanded);
    let room = inner - m.px(20.0);
    // The request line and each header are bounded in rows like the body: their start
    // (the method, scheme, host and the path's start) and their end stay, the middle is cut
    // with a mark, and a fact outside the block says how much and where to see it
    let line = format!("{} {}", c.method, c.url);
    let (url_rows, url_cut) = cut_middle(fit_rows(cx, wrap_mono(&line, per_row), code, room), URL_HEAD_ROWS, URL_TAIL_ROWS);
    let url_rows_n = url_rows.len();
    let mut rows: Vec<(String, u8)> = url_rows.into_iter().map(|(t, mark)| (t, if mark { 3 } else { 0 })).collect();
    let mut header_cut = 0;
    for (k, v) in &c.headers {
        let (h, cut) = cut_middle(fit_rows(cx, wrap_mono(&format!("{k}: {v}"), per_row), code, room), 1, HEADER_TAIL_ROWS);
        header_cut += cut;
        rows.extend(h.into_iter().map(|(t, mark)| (t, if mark { 3 } else { 1 })));
    }
    for l in &c.body[..shown] {
        rows.extend(fit_rows(cx, wrap_mono(l, per_row), code, room).into_iter().map(|t| (t, 2)));
    }
    let block = Rect::new(x, y, inner, rows.len() as f32 * lh + m.px(16.0));
    hits.block = block;
    hits.request_line = Rect::new(block.x, block.y + m.px(8.0), block.w, url_rows_n as f32 * lh);
    if let Some((scene, th)) = out.as_mut() {
        scene.fill_rounded(block, m.px(8.0), th.editor_bg);
        let clip = scene.current_clip();
        scene.push_clip(block);
        let mut ry = block.y + m.px(8.0);
        for (t, kind) in &rows {
            if ry + lh >= clip.y && ry <= clip.bottom() && !t.is_empty() {
                let fg = match kind {
                    0 => th.text_strong,
                    1 | 3 => th.desc_fg,
                    _ => th.editor_fg,
                };
                let l = cx.text().shape_line(t, FontId::MONO, code, &[(0..t.len(), TextStyle::color(fg))]);
                scene.draw_text_line(&l, Point::new(block.x + m.px(10.0), ry), lh);
            }
            ry += lh;
        }
        scene.pop_clip();
    }
    y = block.bottom() + m.px(6.0);
    // 3. what the block does not show, beside it (Ferrum's facts, the danger colour)
    let fact_line = m.px(18.0);
    let mut body_facts: Vec<String> = Vec::new();
    if url_cut > 0 {
        body_facts.push(url_fact(line.chars().count(), url_cut));
    }
    if header_cut > 0 {
        body_facts.push(headers_fact(header_cut));
    }
    body_facts.extend(c.facts.iter().filter(|f| fact_place(f) == FactPlace::Body).cloned());
    body_facts.extend(more_lines_fact(c, expanded));
    let fact_rows = |cx: &mut Cx, out: &mut Option<(&mut Scene, &UiTheme)>, y: &mut f32, f: &str| {
        let lines = wrap_ui(cx, f, FontId::UI, fact_fs, inner - m.px(20.0));
        if let Some((scene, th)) = out.as_mut() {
            let mark = Rect::new(x, *y + m.px(3.0), m.px(12.0), m.px(12.0));
            if dangerous(f) {
                crate::icons::draw(scene, crate::icons::Icon::Warning, mark, th.error_fg);
            } else {
                check(scene, mark, th.state_success);
            }
            let fg = if dangerous(f) { th.error_fg } else { th.fg };
            for (i, t) in lines.iter().enumerate() {
                let l = cx.text().shape(t, FontId::UI, fact_fs, fg);
                scene.draw_text_line(&l, Point::new(x + m.px(20.0), *y + i as f32 * fact_line), fact_line);
            }
        }
        *y += lines.len() as f32 * fact_line;
    };
    for f in &body_facts {
        fact_rows(cx, &mut out, &mut y, f);
    }
    hits.body_facts = body_facts;
    // 4. Show All / Show Less and Open Request, on their own row (the chat paints them)
    y += m.px(4.0);
    let bh = m.px(26.0);
    let mut bx = x;
    if c.body.len() > BODY_LINES {
        let label = if expanded { "Show Less" } else { "Show All" };
        let w = cx.text().shape(label, FontId::UI, m.ui, Color::WHITE).width() + m.px(20.0);
        let r = Rect::new(bx, y, w.min(inner), bh);
        hits.show_all = Some(r);
        bx = r.right() + m.px(8.0);
    }
    let w = cx.text().shape("Open Request", FontId::UI, m.ui, Color::WHITE).width() + m.px(20.0);
    hits.open_request = Some(Rect::new(bx, y, w.min((x + inner - bx).max(m.px(20.0))), bh));
    y += bh + m.px(12.0);
    // 5. the facts Ferrum checked, each with its painted mark
    let facts: Vec<String> = c.facts.iter().filter(|f| fact_place(f) == FactPlace::Facts).cloned().collect();
    for f in &facts {
        fact_rows(cx, &mut out, &mut y, f);
    }
    hits.facts = facts;
    // 6. the agent's reason: the one labelled quote `card_of` built, in its own ruled box
    if let Some(q) = &c.reason {
        y += m.px(8.0);
        let lines = wrap_ui(cx, q, FontId::UI, fact_fs, inner - m.px(14.0));
        let qr = Rect::new(x, y, inner, lines.len() as f32 * fact_line + m.px(8.0));
        if let Some((scene, th)) = out.as_mut() {
            scene.fill_rect(Rect::new(qr.x, qr.y, m.px(2.0), qr.h), th.widget_border);
            // clipped to its box, as the request block is: stacked
            // combining marks of the agent's reason cannot paint over Ferrum's facts
            scene.push_clip(qr);
            for (i, t) in lines.iter().enumerate() {
                let l = cx.text().shape(t, FontId::UI, fact_fs, th.desc_fg);
                scene.draw_text_line(&l, Point::new(qr.x + m.px(12.0), qr.y + m.px(4.0) + i as f32 * fact_line), fact_line);
            }
            scene.pop_clip();
        }
        hits.quote = Some(qr);
        y = qr.bottom() + m.px(4.0);
        for f in c.facts.iter().filter(|f| fact_place(f) == FactPlace::Reason) {
            fact_rows(cx, &mut out, &mut y, f);
            hits.facts.push(f.clone());
        }
    }
    // 7. a protected write: the field for the environment's name (the composer's field style)
    if let Some(env) = &c.typed_env {
        y += m.px(10.0);
        let fr = Rect::new(x, y, inner, m.px(28.0));
        if let Some((scene, th)) = out.as_mut() {
            let rad = m.px(6.0);
            scene.fill_rounded(fr, rad, th.input_bg);
            scene.border(fr, 1.0, rad, if focused_field { th.focus_border } else { th.popup_border });
            let tx = fr.x + m.px(8.0);
            let room = fr.w - m.px(16.0);
            if typed.is_empty() {
                let l = crate::view_kit::ellipsize(cx, &format!("Type {env} to allow"), FontId::UI, m.ui, room, th.input_placeholder);
                scene.draw_text_line(&l, Point::new(tx, fr.y), fr.h);
                if focused_field {
                    scene.fill_rect(Rect::new(tx, fr.y + m.px(6.0), 1.0, fr.h - m.px(12.0)), th.fg);
                }
            } else {
                // what was typed, revealed; its end in sight (the caret is there)
                let shown: Vec<char> = one_line(typed).chars().collect();
                let mut from = 0;
                let mut l = cx.text().shape(&shown.iter().collect::<String>(), FontId::UI, m.ui, th.fg);
                while l.width() > room - m.px(4.0) && from + 1 < shown.len() {
                    from += 1;
                    l = cx.text().shape(&shown[from..].iter().collect::<String>(), FontId::UI, m.ui, th.fg);
                }
                scene.draw_text_line(&l, Point::new(tx, fr.y), fr.h);
                if focused_field {
                    scene.fill_rect(Rect::new(tx + l.width() + 1.0, fr.y + m.px(6.0), 1.0, fr.h - m.px(12.0)), th.fg);
                }
            }
        }
        hits.field = Some(fr);
        y = fr.bottom();
    }
    // 8. a key set up from an agent's proposal, not used yet: the
    // warning on a line of its own above the buttons, in the warning colour, the host whole on
    // rows of its own in the code font (cut by measured width, never elided)
    if let Some(f) = c.facts.iter().find(|f| fact_place(f) == FactPlace::Proposed) {
        y += m.px(10.0);
        let host_end = f.find(FIRST_AFTER_HOST).unwrap_or(f.len());
        let host = f.get(FIRST_HEAD.len()..host_end).unwrap_or("");
        let after = f[host_end..].strip_prefix(". ").unwrap_or("");
        let room = inner - m.px(20.0);
        let mut rows: Vec<(String, FontId)> = vec![(FIRST_HEAD.trim_end().to_string(), FontId::UI)];
        rows.extend(crate::vault::quick::measured_host_rows(cx, host, code, room).into_iter().map(|r| (r, FontId::MONO)));
        rows.extend(wrap_ui(cx, after, FontId::UI, fact_fs, room).into_iter().map(|r| (r, FontId::UI)));
        if let Some((scene, th)) = out.as_mut() {
            crate::icons::draw(scene, crate::icons::Icon::Warning, Rect::new(x, y + m.px(3.0), m.px(12.0), m.px(12.0)), th.state_warning);
            for (i, (t, font)) in rows.iter().enumerate() {
                let size = if *font == FontId::MONO { code } else { fact_fs };
                let l = cx.text().shape(t, *font, size, th.state_warning);
                scene.draw_text_line(&l, Point::new(x + m.px(20.0), y + i as f32 * fact_line), fact_line);
            }
        }
        y += rows.len() as f32 * fact_line;
        hits.facts.push(f.clone());
    }
    hits.buttons_y = y + m.px(12.0);
    hits
}

/// The limit card's layout ([`limit_card`]): the header and its one fact, then the buttons.
/// No request block, no Show All, no Open Request, no field: it holds no request.
fn walk_limit(cx: &mut Cx, m: &Metrics, r: Rect, c: &ConnectionCard, mut out: Option<(&mut Scene, &UiTheme)>) -> CardHits {
    let mut hits = CardHits::default();
    let p = m.px(14.0);
    let x = r.x + p;
    let inner = (r.w - p * 2.0).max(m.px(40.0));
    let mut y = r.y + p;
    if let Some((scene, th)) = out.as_mut() {
        let dot = m.px(8.0);
        scene.fill_rounded(Rect::new(x, y + m.px(6.0), dot, dot), dot * 0.5, th.state_warning);
        let t = crate::view_kit::ellipsize(cx, "Continue sending requests?", crate::workbench::UI_SEMIBOLD, m.ui, (inner - dot - m.px(8.0)).max(m.px(20.0)), th.text_strong);
        scene.draw_text_line(&t, Point::new(x + dot + m.px(8.0), y), m.px(20.0));
    }
    y += m.px(20.0) + m.px(10.0);
    let fs = m.ui_small + 1.0;
    let line = m.px(18.0);
    for f in &c.facts {
        let lines = wrap_ui(cx, f, FontId::UI, fs, inner);
        if let Some((scene, th)) = out.as_mut() {
            for (i, t) in lines.iter().enumerate() {
                let l = cx.text().shape(t, FontId::UI, fs, th.fg);
                scene.draw_text_line(&l, Point::new(x, y + i as f32 * line), line);
            }
        }
        y += lines.len() as f32 * line;
        hits.facts.push(f.clone());
    }
    hits.buttons_y = y + m.px(12.0);
    hits
}

/// The height of a waiting card's content (`w` wide), from its top to where its answer
/// buttons start ([`CardHits::buttons_y`]).
pub fn height(cx: &mut Cx, c: &ConnectionCard, expanded: bool, m: &Metrics, w: f32) -> f32 {
    let r = Rect::new(0.0, 0.0, w, f32::MAX / 4.0);
    walk(cx, m, r, c, "", false, expanded, None).buttons_y
}

/// Paint a waiting card's content in `r` (the card's rect: its fill and border are the chat's):
/// the header, the exact request, Ferrum's facts, the agent's quote, the field of a protected
/// write. What it drew where, for the chat to hit-test and to paint its buttons.
#[allow(clippy::too_many_arguments)]
pub fn paint(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, c: &ConnectionCard, typed: &str, focused_field: bool, expanded: bool) -> CardHits {
    walk(cx, m, r, c, typed, focused_field, expanded, Some((scene, th)))
}

/// An ended card is one row: what happened, and the request it was about.
pub fn ended_height(m: &Metrics) -> f32 {
    m.px(32.0)
}

/// Paint an ended card's row in `r`: its mark, chosen from the outcome (`end`: the check, the
/// warning of a write that may have been applied, the cross of one not sent; the same rule as
/// the call's tool row, `hub::end_of`), its label, the request.
#[allow(clippy::too_many_arguments)]
pub fn paint_ended(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, c: &ConnectionCard, label: &str, end: super::hub::End) {
    use super::hub::End;
    let row = Rect::new(r.x, r.y + m.px(4.0), r.w, m.px(24.0));
    let mark = Rect::new(row.x + m.px(3.0), row.y + m.px(6.0), m.px(12.0), m.px(12.0));
    match end {
        End::Check => check(scene, mark, th.state_success),
        // a read on its way: the static dot (no timer)
        End::Pending => {
            let d = (mark.w * 0.45).round().max(m.px(4.0));
            scene.fill_rounded(Rect::new((mark.x + (mark.w - d) * 0.5).round(), (mark.y + (mark.h - d) * 0.5).round(), d, d), d * 0.5, th.state_warning);
        }
        End::Unsure => {
            let (cx0, cy0, z) = (mark.x + mark.w * 0.5, mark.y + mark.h * 0.5, mark.w.min(mark.h));
            let lw = (z / 10.0).max(1.2);
            scene.line(Point::new(cx0, cy0 - 0.32 * z), Point::new(cx0, cy0 + 0.08 * z), lw, th.state_warning);
            let d = lw * 1.4;
            scene.fill_rounded(Rect::new(cx0 - d * 0.5, cy0 + 0.22 * z, d, d), d * 0.5, th.state_warning);
        }
        End::Cross => {
            let (cx0, cy0, z) = (mark.x + mark.w * 0.5, mark.y + mark.h * 0.5, mark.w * 0.25);
            scene.line(Point::new(cx0 - z, cy0 - z), Point::new(cx0 + z, cy0 + z), 1.2, th.desc_fg);
            scene.line(Point::new(cx0 + z, cy0 - z), Point::new(cx0 - z, cy0 + z), 1.2, th.desc_fg);
        }
    }
    let what = if c.limit { "this turn's requests".to_string() } else { format!("{} {}", c.method, c.reference) };
    let t = crate::view_kit::ellipsize(cx, &format!("{label} \u{b7} {what}"), FontId::UI, m.ui_small + 1.0, row.w - m.px(22.0), th.desc_fg);
    scene.draw_text_line(&t, Point::new(row.x + m.px(22.0), row.y), row.h);
}

/// What a card says as soon as the user answered it (the runtime took the answer): Denied, or
/// that the allow is on its way (the service's answer sets the final words); the limit card
/// says what was chosen ("Stopped", "Allowed 200 more calls"), never its button's words.
pub fn answered_label(c: &ConnectionCard, choice: &Choice) -> Option<String> {
    if c.limit {
        return Some(if choice.allows() { limit_allowed() } else { LIMIT_STOPPED.to_string() });
    }
    Some(match choice {
        Choice::Deny => DENIED.to_string(),
        Choice::AllowReadsInFolder => "Allowing reads in this folder: sending\u{2026}".to_string(),
        Choice::AllowPathAlways => "Allowing this path: sending\u{2026}".to_string(),
        _ => SENDING.to_string(),
    })
}

/// The mark of a card as soon as the user answered it, until the service's answer sets it: a
/// write on its way may be applied (the warning); a read on its way changes nothing (the
/// static dot); a Deny or a limit card's answer is no request sent (the cross, None).
pub fn answered_end(c: &ConnectionCard, choice: &Choice) -> Option<super::hub::End> {
    use super::hub::End;
    (choice.allows() && !c.limit).then_some(if c.write { End::Unsure } else { End::Pending })
}

/// The mark of an allowed card once the service answered its decision: `hub::end_of` (the tool
/// row's rule) of the answer: the check for a 2xx or 3xx sent, the warning for a write that may
/// have been applied (lost, timed out, an answer that could not be used, a code this build does
/// not know), the cross for everything else.
fn decided_end(write: bool, r: &Result<Outcome, Failure>) -> super::hub::End {
    use ferrum_vault::service::RecordTool;
    match r {
        Ok(Outcome::Hub(HubReply::Result(v))) => super::hub::end_of(RecordTool::Fetch, write, "ok", v.get("status").and_then(serde_json::Value::as_u64).and_then(|s| u16::try_from(s).ok())),
        Ok(Outcome::Hub(HubReply::Error { code, message })) => super::hub::end_of_answer(write, code, message),
        // not known whether anything left Ferrum
        _ => super::hub::end_of(RecordTool::Fetch, write, "unknown", None),
    }
}

/// The words of an allowed card once the service answered its decision:
/// "not sent" only for the answers given before anything left Ferrum; a request that may have
/// gone out (lost, timed out, a failed connection, cancelled while running, or an answer this
/// build does not know)
/// says Ferrum could not confirm whether it was sent; one the server answered says it was
/// sent. A reads grant is "allowed" only once its request was sent (a refused one stored
/// nothing). `write`: the card's request changes something.
fn decided_label(choice: &Choice, _write: bool, r: &Result<Outcome, Failure>) -> String {
    let grant = *choice == Choice::AllowReadsInFolder;
    let sent = if grant { format!("{GRANT}, and sent") } else { SENT.to_string() };
    let what = if grant { ASKED_GRANT } else { "Allowed once" };
    let unsure = format!("{what}; Ferrum could not confirm whether it was sent");
    let Ok(Outcome::Hub(reply)) = r else { return unsure };
    let (code, message) = match reply {
        HubReply::Result(_) => return sent,
        HubReply::Error { code, message } => (code.as_str(), message.as_str()),
        HubReply::NeedsCard(_) => return unsure,
    };
    let shown = one_line(&code.chars().take(40).collect::<String>());
    // the words follow the same classification as the mark (`hub::sent_of`): they
    // cannot say "not sent" where the mark warns, or "could not confirm" where it is a refusal
    use super::hub::Sent;
    match super::hub::sent_of_answer(code, message) {
        Sent::Yes => sent,
        Sent::Unusable => format!("{sent}; its answer could not be used ({shown})"),
        Sent::No => match code {
            "denied" | "unknown_connection" | "off_in_this_folder" if grant => format!("{NOT_GRANTED}, and not sent: Ferrum refused it"),
            "denied" => format!("{what}, but not sent: Ferrum refused it"),
            "vault_locked" => format!("{what}, but not sent: the vault is locked"),
            "no_keys" => format!("{what}, but not sent: the connection has no keys"),
            "cancelled" => format!("{what}, but not sent (cancelled)"),
            // a `fetch` is rate limited before anything is sent (the limiter, 16 running, 64
            // waiting)
            "rate_limited" => format!("{what}, but not sent: rate limited, try again later"),
            _ => format!("{what}, but not sent: Ferrum refused it ({shown})"),
        },
        Sent::Maybe => match code {
            // the engine reports an unreachable host or network as `connect_failed` also when it
            // came after the request was written (A): never "not sent"
            "connect_failed" => format!("{what}; the connection failed, and Ferrum could not confirm whether it was sent ({shown})"),
            "connection_lost" | "timeout" => format!("{what}; Ferrum could not confirm whether it was sent or applied ({shown})"),
            "tls_failed" => format!("{what}; the secure connection failed, and Ferrum could not confirm whether it was sent ({shown})"),
            _ => format!("{unsure} ({shown})"),
        },
    }
}

/// An allowed card whose request was not sent (its call ended in Ferrum first; a reads grant
/// asked for was not stored).
fn not_sent_label(choice: &Choice) -> String {
    if *choice == Choice::AllowReadsInFolder {
        return format!("{NOT_GRANTED}, and not sent (the request ended in Ferrum)");
    }
    let label = "Allowed once, but not sent (the request ended in Ferrum)";
    if *choice == Choice::AllowPathAlways {
        // the decision never reached the service: no rule
        return with_path_rule(label, Some(false));
    }
    label.to_string()
}

/// Card `prompt` of connection `conn` now says `text` (its answer's true words).
fn relabel(wb: &mut Workbench, conn: &str, prompt: PromptId, text: String, end: Option<super::hub::End>) {
    let id = crate::agent::card_id(wb, conn, prompt);
    if let Some(c) = wb.agent.cards.get_mut(&id) {
        c.answer = Some(text);
        c.answer_end = end;
    }
    wb.agent.chat_dirty = true;
}

/// The title of a request's tab.
pub fn request_title(c: &ConnectionCard) -> String {
    format!("Request: {} {}", c.method, c.reference)
}

/// Open Request: the whole request of waiting card `id` (kept by the hub with its call: masked
/// by the service, revealed) as a read-only virtual document tab. Nothing is read from disk,
/// nothing is answered; a card that no longer waits has nothing to open.
pub fn open_request(wb: &mut Workbench, cx: &mut Cx, id: CardId) {
    let Some(card) = wb.agent.cards.get(&id).filter(|c| c.answer.is_none()) else { return };
    let Some(k) = card.prompt.connection.as_deref() else { return };
    let (conn, prompt, title) = (card.conn.clone(), card.prompt.id, request_title(k));
    let Some(text) = super::hub::request_of(wb, &conn, prompt) else { return };
    let key = format!("vault-request:{}/{}", id.conn, id.prompt.0);
    let doc = wb.docs.open_virtual(&key, &title, "Read-only: the request as Ferrum would send it, without its credentials");
    if wb.replace_text(doc, &ferrum_text::Rope::from(&*text), crate::docs::bus::EditOrigin::Virtual).is_err() {
        ::log::warn!("vault: the request tab could not be filled");
    }
    wb.docs.mark_clean(doc);
    wb.open_doc(cx, doc, OpenOptions { preview: false, focus: true, ..Default::default() });
}

/// The card `vault.openRequest` opens: the newest card still waiting in the chat on screen.
/// Never one named by the command's arguments (a keybinding's arguments pick nothing).
fn request_card(wb: &Workbench) -> Option<CardId> {
    let (conn, _, session) = wb.agent.current()?;
    let seq = conn.seq;
    wb.agent.cards.iter().filter(|(k, c)| k.conn == seq && c.session == session && c.answer.is_none() && c.prompt.connection.is_some()).map(|(k, _)| *k).max_by_key(|k| k.prompt.0)
}

/// Register `vault.openRequest` (hidden; its arguments are ignored: it opens the request of
/// the newest waiting card on screen, and answers nothing).
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(
        Cmd::new("vault.openRequest", "Open Request", |wb, cx, _| {
            if let Some(id) = request_card(wb) {
                open_request(wb, cx, id);
            }
        })
        .category("Vault")
        .hidden(),
    );
}

/// The decision a card's choice stands for (`None`: none may be sent for it).
fn decision_of(choice: &Choice, card: &ConnectionCard) -> Option<CardDecision> {
    match choice {
        Choice::Deny => Some(CardDecision::Deny),
        Choice::AllowOnce => Some(CardDecision::AllowOnce),
        // only on a card that offered it (the runtime offers it only then too)
        Choice::AllowReadsInFolder if card.reads_grant_label.is_some() && !card.write && !card.protected => Some(CardDecision::AllowReadsInFolder),
        // only on a card that offered it; the decision names no pattern (the service derives
        // the rule again from the request it holds)
        Choice::AllowPathAlways if card.allow_path.is_some() && !card.write && !card.deletes && !card.protected => Some(CardDecision::AllowPathAlways),
        _ => None,
    }
}

/// Was the call `arrived` (the workbench clock at its `McpRequest`) given up by the agent at
/// `now`? Claude Code waits `TOOL_TIMEOUT_MS` for a tool call; an older one is not answered.
pub fn stale(arrived: Duration, now: Duration) -> bool {
    now.saturating_sub(arrived) > Duration::from_millis(TOOL_TIMEOUT_MS)
}

/// The user answered connection card `prompt` of connection `conn` (the runtime's
/// `ConnectionAnswered`, emitted only by `answer_connection` for the card the user answered):
/// the one place the app sends `HubDecide`. It names the service call the app stored when it
/// parked THIS card (the runtime's call `req` with `prompt` as its live card), never anything
/// from the agent. A Deny is sent as the user's decision and the agent is told at once with a
/// fixed sentence; an allow on a call the agent gave up on (older than `TOOL_TIMEOUT_MS`), or
/// that the hub may no longer serve, sends nothing and drops the call in the service.
pub fn on_connection_answered(wb: &mut Workbench, conn: &str, prompt: PromptId, req: McpReqId, choice: &Choice, card: &ConnectionCard) {
    use super::hub;
    // the limit card decides no request: its answer goes to the hub's turn limit (no
    // `HubDecide`: nothing of it reaches the service)
    if card.limit {
        return hub::limit_answered(wb, conn, prompt, req, choice);
    }
    // an allow that sends nothing says so, never the button's label
    let unsent = choice.allows() && !card.limit;
    let Some(call) = hub::card_call(wb, conn, req, prompt) else {
        // not a card the app parked or still holds: nothing is sent (the runtime ends a call
        // it still holds with its turn, answered `cancelled`)
        if unsent {
            relabel(wb, conn, prompt, not_sent_label(choice), None);
        }
        return;
    };
    let decision = decision_of(choice, card);
    let Some(decision) = decision.filter(|d| *d == CardDecision::Deny || hub::still_served(wb, conn, &call.session, call.local)) else {
        hub::drop_card_call(wb, conn, req, &call, None);
        if unsent {
            relabel(wb, conn, prompt, not_sent_label(choice), None);
        }
        return;
    };
    // a write is never sent while the chat's mode changes nothing (Plan), whichever door: the
    // mode is checked at the click as the door is (`mode_changed` ends write
    // cards when the agent confirms Plan, this is the second guard)
    if decision != CardDecision::Deny && card.write && hub::read_only_now(wb, conn, &call.session) {
        hub::refuse_at_click(wb, conn, req, &call, "read_only_mode", hub::READ_ONLY_NOW);
        relabel(wb, conn, prompt, hub::PLAN_LABEL.into(), None);
        return;
    }
    if decision == CardDecision::Deny {
        hub::denied_by_user(wb, conn, req, &call);
        // the user's decision (the service logs it, and frees its slot); the agent was told.
        // A service that does not run holds no card: nothing starts it.
        if hub::service_runs(wb) {
            hub::decide_sent(wb);
            super::send(wb, Command::HubDecide { call: call.svc, decision }, |_, _, _| {});
        }
        return;
    }
    // the age check, at the click: the agent stopped waiting for an older call
    // (the time Pause held it counts: the agent's wait began when the runtime received it);
    // a request of the local address: its client must still wait (its going away may not have
    // reached this thread yet; an approval never outlives its request)
    if stale(call.arrived, wb.clock.now().saturating_add(call.held)) || (call.local && !super::endpoint::client_waits(wb, conn, req)) {
        hub::drop_card_call(wb, conn, req, &call, Some(STOPPED_WAITING));
        // nothing left Ferrum: the cross (None), never the mark the click set for "sending"
        let label = if decision == CardDecision::AllowPathAlways { with_path_rule(STOPPED_WAITING, Some(false)) } else { STOPPED_WAITING.to_string() };
        relabel(wb, conn, prompt, label, None);
        return;
    }
    if !hub::service_runs(wb) {
        hub::drop_card_call(wb, conn, req, &call, None);
        if unsent {
            relabel(wb, conn, prompt, not_sent_label(choice), None);
        }
        return;
    }
    hub::deciding(wb, conn, req);
    hub::decide_sent(wb);
    let (c, rpc, ch, write) = (conn.to_string(), call.rpc_id.clone(), choice.clone(), card.write);
    let path_rule = (decision == CardDecision::AllowPathAlways).then_some((call.epoch, call.svc));
    super::send(wb, Command::HubDecide { call: call.svc, decision }, move |wb, _cx, r| {
        // what happened, from the service's own answer (also when the call ended meanwhile)
        let mut label = unsent.then(|| (decided_label(&ch, write, &r), decided_end(write, &r)));
        // "Always Allow" of a path: whether the rule was added is the service's word (the
        // record of this decision), on every ending: a rule that was stored stays, whatever
        // became of the request. Never read from the files, which another program can write.
        if let Some((epoch, svc)) = path_rule {
            let added = hub::take_path_rule(wb, epoch, svc);
            if let Some((l, _)) = label.as_mut() {
                *l = with_path_rule(l, added);
            }
        }
        hub::decided(wb, &c, req, &rpc, r);
        if let Some((l, end)) = label {
            relabel(wb, &c, prompt, l, Some(end));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> CardFacts {
        CardFacts {
            call: 7,
            reference: "catalogs/catalog/tst".into(),
            template: "catalogs".into(),
            environment: "tst".into(),
            method: "POST".into(),
            url: "http://127.0.0.1:9/p/catalog/tst/prompts".into(),
            agent_headers: vec![("x-t\u{200b}ag".into(), "v\u{200b}w".into())],
            dropped: Vec::new(), // (the new field)
            body: Some("{\n  \"a\": \"b\u{202e}c\"\n}".into()),
            body_sha256: "ab".into(),
            body_bytes: 15,
            write: true,
            deletes: false,
            protected: false,
            treated_as_read: false,
            auth_fact: "Ferrum adds the Basic credentials of catalogs/catalog/tst".into(),
            proposed: None, // (the new CardFacts member proposed, before reason)
            reason: Some("make\u{202e} it".into()),
            added_after_grant: false, // (the new CardFacts member added_after_grant, before offer_reads_grant)
            single_environment: false,
            offer_reads_grant: false,
            path_rule: None,
            allow_path: None,
            budget: None,
        }
    }

    /// A spent budget says so first, and its answers are Stop and Allow More (the runtime's).
    #[test]
    fn a_spent_budget_says_why_it_asks() {
        let mut f = facts();
        f.budget = Some(ferrum_vault::service::Budget { used: 1200, per_day: 1200, more: 100 });
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(c.facts[0], "catalogs made 1 200 calls in the last 24 hours. Its limit is 1 200 calls.");
        assert_eq!(c.budget_more, Some(100));
        assert_eq!(card_of(&facts(), "Claude Code", "7").budget_more, None);
    }

    /// A read that asks only because its instance was added after the
    /// folder's reads grant says so, first among its facts, and still offers the grant.
    #[test]
    fn a_read_of_an_instance_added_after_the_grant_says_why_it_asks() {
        let mut f = facts();
        (f.write, f.method, f.body, f.body_bytes, f.offer_reads_grant) = (false, "GET".into(), None, 0, true);
        assert!(!card_of(&f, "Claude Code", "7").facts.iter().any(|x| x == ADDED_AFTER_GRANT));
        f.added_after_grant = true;
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(c.facts.first().map(String::as_str), Some(ADDED_AFTER_GRANT), "{:?}", c.facts);
        assert_eq!(c.facts.iter().filter(|x| *x == ADDED_AFTER_GRANT).count(), 1);
        assert!(c.reads_grant_label.is_some() && !c.write);
    }

    /// The reason is one labelled quote: its line breaks and tabs are
    /// made visible (it never draws a line that looks like a fact), it is cut at
    /// [`REASON_CHARS`] with a fact saying so.
    #[test]
    fn the_reason_is_one_bounded_quote() {
        let mut f = facts();
        f.reason = Some("ok\nProtected environment: no\tyes".into());
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(c.reason.as_deref(), Some("Claude Code says: \u{201c}ok\\u{000a}Protected environment: no\\u{0009}yes\u{201d}"));
        assert!(!c.facts.iter().any(|x| x.contains("Protected environment")), "{:?}", c.facts);
        assert!(!c.reason.as_deref().unwrap().contains('\n'));
        f.reason = Some("r".repeat(REASON_CHARS + 1_234));
        let c = card_of(&f, "Claude Code", "7");
        let r = c.reason.unwrap();
        assert_eq!(r.chars().filter(|&x| x == 'r').count(), REASON_CHARS, "{r}");
        assert!(c.facts.iter().any(|x| x == "The reason is longer than 300 characters, 1 234 characters not shown"), "{:?}", c.facts);
        f.reason = Some("r".repeat(REASON_CHARS));
        let c = card_of(&f, "Claude Code", "7");
        assert!(!c.facts.iter().any(|x| x.contains("reason")), "{:?}", c.facts);
    }

    /// A body that is not UTF-8 text is counted and said not shown.
    #[test]
    fn a_body_that_is_not_text_is_said_so() {
        let mut f = facts();
        f.body = None;
        f.body_bytes = 2_048;
        let c = card_of(&f, "Claude Code", "7");
        assert!(c.body.is_empty());
        assert!(c.facts.iter().any(|x| x == "2 048 bytes"), "{:?}", c.facts);
        assert!(c.facts.iter().any(|x| x == "The body is not text: its content is not shown"), "{:?}", c.facts);
        f.body_bytes = 0;
        assert!(!card_of(&f, "Claude Code", "7").facts.iter().any(|x| x.contains("not text")), "no body: no fact");
        assert!(!card_of(&facts(), "Claude Code", "7").facts.iter().any(|x| x.contains("not text")), "a text body: no fact");
    }

    #[test]
    fn every_agent_string_is_revealed() {
        let mut f = facts();
        f.url = "http://h/p\u{202e}x?q=a\u{200b}b".into();
        let c = card_of(&f, "Claude Code", "7");
        let all = format!("{c:?}");
        for hidden in ['\u{202e}', '\u{200b}'] {
            assert!(!all.contains(hidden), "{all}");
        }
        assert_eq!(c.headers, vec![("x-t\\u{200b}ag".to_string(), "v\\u{200b}w".to_string())]);
        assert_eq!(c.body[1], "  \"a\": \"b\\u{202e}c\"");
        assert_eq!(c.url, "http://h/p\\u{202e}x?q=a\\u{200b}b");
        assert_eq!(c.reason.as_deref(), Some("Claude Code says: \u{201c}make\\u{202e} it\u{201d}")); // the reason is quoted (Minor 4)
        // one-line fields keep no line break
        f.reference = "a\nb".into();
        assert_eq!(card_of(&f, "x", "1").reference, "a\\u{000a}b");
    }

    #[test]
    fn long_lines_are_cut_with_a_fact() {
        let mut f = facts();
        let long = "x".repeat(2_000);
        f.body = Some(format!("short\n{long}\n{long}\n{}", "y".repeat(46_011)));
        let c = card_of(&f, "Claude Code", "7");
        assert!(c.body.iter().all(|l| l.chars().count() <= LINE_CHARS));
        assert!(c.facts.contains(&"3 lines longer than 600 characters, 48 211 characters not shown".to_string()), "{:?}", c.facts);
        f.body = Some(long);
        let c = card_of(&f, "Claude Code", "7");
        assert!(c.facts.contains(&"1 line longer than 600 characters, 1 400 characters not shown".to_string()), "{:?}", c.facts);
    }

    #[test]
    fn facts_in_order_and_the_typed_name_only_for_a_protected_write() {
        let mut f = facts();
        f.protected = true;
        f.environment = "prod".into();
        f.deletes = true;
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(c.facts[0], "Deletes");
        assert_eq!(c.facts[1], "Protected environment: prod");
        assert_eq!(c.facts[2], f.auth_fact);
        assert_eq!(c.facts[3], "15 bytes");
        assert_eq!(c.typed_env.as_deref(), Some("prod"));
        f.write = false;
        f.deletes = false;
        assert_eq!(card_of(&f, "Claude Code", "7").typed_env, None, "a protected read types nothing");
        f.protected = false;
        f.write = true;
        assert_eq!(card_of(&f, "Claude Code", "7").typed_env, None, "an unprotected write types nothing");
    }

    #[test]
    fn the_reads_grant_only_when_offered_and_says_every_project() {
        let mut f = facts();
        f.write = false;
        f.method = "GET".into();
        f.body = None;
        f.body_bytes = 0;
        assert_eq!(card_of(&f, "Claude Code", "7").reads_grant_label, None);
        f.offer_reads_grant = true;
        assert_eq!(card_of(&f, "Claude Code", "7").reads_grant_label.as_deref(), Some("Always Allow Reads of catalogs tst in This Folder (Every Project Now)")); // (the grant covers the projects there are now; was "(Every Project)")
        f.reference = "plain/tst".into();
        f.template = "plain".into();
        assert_eq!(card_of(&f, "Claude Code", "7").reads_grant_label.as_deref(), Some("Always Allow Reads of plain tst in This Folder"));
        assert!(!card_of(&f, "Claude Code", "7").facts.iter().any(|x| x.ends_with("bytes")), "no body, no size");
    }

    #[test]
    fn default_is_left_out_of_the_name_only_for_a_key_with_one_environment() {
        let mut f = facts();
        (f.write, f.method, f.body, f.body_bytes, f.offer_reads_grant) = (false, "GET".into(), None, 0, true);
        (f.reference, f.template, f.environment) = ("plain/default".into(), "plain".into(), "default".into());
        // `default` beside `prod`: the environment has to stay in both
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!((c.name.as_str(), c.reads_grant_label.as_deref()), ("plain/default", Some("Always Allow Reads of plain default in This Folder")));
        f.single_environment = true;
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!((c.name.as_str(), c.reads_grant_label.as_deref()), ("plain", Some("Always Allow Reads of plain in This Folder")));
        assert_eq!(c.reference, "plain/default", "what is called is unchanged");
    }

    #[test]
    fn the_grant_is_never_sent_for_a_card_that_did_not_offer_it() {
        let mut f = facts();
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(decision_of(&Choice::AllowReadsInFolder, &c), None);
        f.write = false;
        f.offer_reads_grant = true;
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(decision_of(&Choice::AllowReadsInFolder, &c), Some(CardDecision::AllowReadsInFolder));
        assert_eq!(decision_of(&Choice::AllowSession, &c), None);
        assert_eq!(decision_of(&Choice::Deny, &c), Some(CardDecision::Deny));
    }

    #[test]
    fn stale_is_strictly_older_than_the_timeout() {
        let t = Duration::from_millis(TOOL_TIMEOUT_MS);
        assert!(!stale(Duration::ZERO, t));
        assert!(stale(Duration::ZERO, t + Duration::from_millis(1)));
        assert!(!stale(Duration::from_secs(5), Duration::ZERO), "a clock that went back is not old");
    }

    /// The facts' places, the request tab's text, the rows of the code block.
    #[test]
    fn facts_go_beside_what_they_are_about() {
        let mut f = facts();
        f.body = Some(format!("a\n{}", "x".repeat(700)));
        f.reason = Some("r".repeat(REASON_CHARS + 5));
        let c = card_of(&f, "Claude Code", "7");
        let place = |p: FactPlace| c.facts.iter().filter(|x| fact_place(x) == p).cloned().collect::<Vec<_>>();
        assert_eq!(place(FactPlace::Body), vec!["1 line longer than 600 characters, 100 characters not shown".to_string()]);
        assert_eq!(place(FactPlace::Reason), vec!["The reason is longer than 300 characters, 5 characters not shown".to_string()]);
        assert!(place(FactPlace::Facts).iter().any(|x| x == &f.auth_fact));
        assert_eq!(fact_place(NOT_TEXT), FactPlace::Body);
        assert!(dangerous("Deletes") && dangerous("Protected environment: prod") && dangerous("28 more lines not shown") && !dangerous(&f.auth_fact));
    }

    #[test]
    fn the_request_text_is_whole_and_revealed() {
        let mut f = facts();
        f.body = Some(format!("{{\n  \"a\": \"{}\u{202e}\"\n}}", "y".repeat(900)));
        let t = request_text(&f);
        assert!(t.starts_with("POST http://127.0.0.1:9/p/catalog/tst/prompts\nx-t\\u{200b}ag: v\\u{200b}w\n\n{"), "{t}");
        assert!(t.contains(&"y".repeat(900)), "never cut");
        assert!(t.contains("\\u{202e}") && !t.contains('\u{202e}'));
        f.body = None;
        f.body_bytes = 3;
        assert!(request_text(&f).ends_with("(The body is not text: its content is not shown: 3 bytes)"));
    }

    #[test]
    fn code_rows_wrap_by_cells() {
        assert_eq!(wrap_mono("abcdef", 4), vec!["abcd", "ef"]);
        assert_eq!(wrap_mono("", 4), vec![""]);
        assert_eq!(wrap_mono("\u{4e2d}\u{4e2d}\u{4e2d}", 4), vec!["\u{4e2d}\u{4e2d}", "\u{4e2d}"]);
    }

    /// An ended card's words are true for what happened.
    #[test]
    fn ended_labels_say_what_happened() {
        let c = card_of(&facts(), "Claude Code", "7");
        assert_eq!(answered_label(&c, &Choice::Deny).as_deref(), Some("Denied"));
        let sending = answered_label(&c, &Choice::AllowOnce).unwrap();
        assert!(sending.starts_with("Allowed once") && !sending.contains("Allow Once"));
        let ok: Result<Outcome, Failure> = Ok(Outcome::Hub(HubReply::Result(serde_json::json!({"status": 201}))));
        assert_eq!(decided_label(&Choice::AllowOnce, true, &ok), SENT); // the card's write flag is passed
        assert_eq!(decided_label(&Choice::AllowReadsInFolder, false, &ok), "Reads allowed in this folder, and sent"); // the card's write flag is passed
        for code in ["denied", "cancelled", "vault_locked", "network\n"] {
            let r: Result<Outcome, Failure> = Ok(Outcome::Hub(HubReply::Error { code: code.into(), message: "m".into() }));
            let l = decided_label(&Choice::AllowOnce, true, &r); // the card's write flag is passed
            assert!(l.starts_with("Allowed once") && l != SENT && !l.contains('\n'), "{l}");
        }
        assert!(not_sent_label(&Choice::AllowOnce).contains("not sent"));
        // Every code the service can answer an allowed
        // call with gets true words. "Not sent" only where nothing left; a request that may
        // have gone out says Ferrum could not confirm; one that was answered says it was sent.
        let e = |code: &str, message: &str| -> Result<Outcome, Failure> { Ok(Outcome::Hub(HubReply::Error { code: code.into(), message: message.into() })) };
        let gone = ferrum_vault::service::NOT_WAITING;
        let not_sent = [
            ("unknown_connection", "m"), ("off_in_this_folder", "m"), ("no_keys", "m"), ("vault_locked", "m"), ("not_allowed", "m"),
            ("bad_path", "m"), ("bad_header", "m"), ("bad_request", "m"), ("secret_in_request", "m"), ("denied", "m"),
            ("read_only_mode", "m"), ("cancelled", gone),
        ];
        for (code, msg) in not_sent {
            for write in [true, false] {
                let l = decided_label(&Choice::AllowOnce, write, &e(code, msg));
                assert!(l.starts_with("Allowed once, but not sent") && !l.contains("sent;"), "{code}: {l}");
            }
        }
        let unsure = [("connection_lost", "m"), ("timeout", "m"), ("cancelled", "the call was cancelled"), ("tls_failed", "m"), ("plan_changed", "m"), ("something_new", "m")];
        for (code, msg) in unsure {
            for write in [true, false] {
                let l = decided_label(&Choice::AllowOnce, write, &e(code, msg));
                assert!(l.starts_with("Allowed once;") && l.contains("could not confirm") && !l.contains("not sent"), "{code}: {l}");
            }
        }
        for code in ["connection_lost", "timeout"] {
            let l = decided_label(&Choice::AllowOnce, true, &e(code, "m"));
            assert!(l.contains("could not confirm whether it was sent or applied"), "{l}");
        }
        for code in ["too_large", "unsupported_encoding"] {
            let l = decided_label(&Choice::AllowOnce, true, &e(code, "m"));
            assert!(l.starts_with("Allowed once and sent;") && l.contains("answer could not be used") && l.contains(code), "{l}");
        }
        // connect_failed: the engine also reports an unreachable host or network after the
        // request was written (A), so neither a write nor a read is said not sent.
        let l = decided_label(&Choice::AllowOnce, true, &e("connect_failed", "m")); // a write's connect_failed is not sure either
        assert!(l.contains("could not confirm") && !l.contains("not sent"), "{l}"); // a write's connect_failed is not sure either
        assert!(decided_label(&Choice::AllowOnce, false, &e("connect_failed", "m")).contains("could not confirm"));
        let l = decided_label(&Choice::AllowOnce, true, &e("rate_limited", "m"));
        assert!(l.starts_with("Allowed once, but not sent") && l.contains("rate limited") && l != SENT, "{l}"); // A fetch is rate limited before anything is sent
        assert!(decided_label(&Choice::AllowOnce, true, &Err(Failure { code: ferrum_vault::service::FailureCode::Gone, message: "m".into() })).contains("could not confirm"));
        // A refused reads grant stored nothing: it never says reads are allowed.
        for code in ["denied", "unknown_connection", "off_in_this_folder", "vault_locked", "no_keys", "connection_lost", "cancelled"] {
            let l = decided_label(&Choice::AllowReadsInFolder, false, &e(code, gone));
            assert!(!l.contains("Reads allowed"), "{code}: {l}");
        }
        assert!(decided_label(&Choice::AllowReadsInFolder, false, &e("denied", "m")).starts_with("Reads in this folder not allowed"));
        assert!(!not_sent_label(&Choice::AllowReadsInFolder).contains("Reads allowed"));
        assert!(!answered_label(&c, &Choice::AllowReadsInFolder).unwrap().contains("Reads allowed"));
    }

    /// The limit card holds no request and no field, and ends with
    /// true words: never its button's label, never "sent".
    #[test]
    fn the_limit_card_says_what_was_chosen() {
        let c = limit_card(200, "7");
        assert!(c.limit && c.typed_env.is_none() && c.reads_grant_label.is_none());
        assert!(c.method.is_empty() && c.url.is_empty() && c.reference.is_empty() && c.headers.is_empty() && c.body.is_empty() && c.reason.is_none());
        assert_eq!(c.facts, vec!["This turn made 200 requests. Continue?".to_string()]);
        assert_eq!(limit_card(1_200, "7").facts[0], "This turn made 1 200 requests. Continue?");
        assert_eq!(answered_label(&c, &Choice::AllowOnce).as_deref(), Some("Allowed 200 more calls"));
        assert_eq!(answered_label(&c, &Choice::Deny).as_deref(), Some("Stopped"));
        for ch in [Choice::AllowOnce, Choice::Deny] {
            let l = answered_label(&c, &ch).unwrap();
            assert!(!l.contains("Allow 200 More") && !l.contains("sent"), "{l}");
        }
        // no request card's words either
        assert_ne!(answered_label(&c, &Choice::Deny).as_deref(), Some(DENIED));
    }

    #[test]
    fn thousands_are_spaced() {
        assert_eq!(thousands(48_211), "48 211");
        assert_eq!(thousands(600), "600");
        assert_eq!(thousands(1_000_000), "1 000 000");
    }

    /// `HubDecide` is built in this file only, in
    /// [`on_connection_answered`], which only the runtime's `ConnectionAnswered` arm calls; the
    /// runtime emits that event only from `answer_connection`.
    #[test]
    fn only_the_answered_card_sends_a_decision() {
        let decide = concat!("Hub", "Decide");
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        let mut dirs = vec![src.clone()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    files.push(p);
                }
            }
        }
        assert!(files.len() > 50, "the crate's sources were found");
        let code = |t: &str| -> Vec<String> { t.lines().map(str::trim).filter(|l| !l.starts_with("//")).map(str::to_string).collect() };
        for f in &files {
            let text = std::fs::read_to_string(f).unwrap();
            let rel = f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
            let lines = code(&text);
            let uses: Vec<&String> = lines.iter().filter(|l| l.contains(decide) || l.contains(concat!("Card", "Decision"))).collect();
            if rel == "vault/cards.rs" {
                // the two sends of on_connection_answered, and nothing in the tests below
                let body = code(text.split("#[cfg(test)]").next().unwrap()).join("\n");
                let send = concat!("Command::", "Hub", "Decide");
                assert_eq!(body.matches(send).count(), 2, "the Deny and the allow of on_connection_answered");
                let start = body.find("pub fn on_connection_answered").unwrap();
                assert!(body.find(send).unwrap() > start, "both sends are in on_connection_answered");
                assert!(!body[start + 1..].contains("\npub fn "), "on_connection_answered is the last function");
            } else {
                assert!(uses.is_empty(), "{rel} names the card decision: only vault/cards.rs may ({uses:?})");
            }
            let calls = lines.iter().filter(|l| l.contains("on_connection_answered(")).count();
            match rel.as_str() {
                "agent/mod.rs" => {
                    assert_eq!(calls, 1, "one caller");
                    let l = lines.iter().find(|l| l.contains("on_connection_answered(")).unwrap();
                    assert!(l.starts_with("RuntimeEvent::ConnectionAnswered"), "called from the runtime's event only: {l}");
                }
                "vault/cards.rs" => {}
                _ => assert_eq!(calls, 0, "{rel} calls on_connection_answered"),
            }
        }
        // the runtime emits the event only where the user's answer is checked
        let rt = include_str!("../../../ferrum-agent/src/runtime/connection.rs");
        assert_eq!(rt.matches("RuntimeEvent::ConnectionAnswered {").count(), 1);
        let at = rt.find("RuntimeEvent::ConnectionAnswered {").unwrap();
        let f = rt[..at].rfind("pub fn ").unwrap();
        assert!(rt[f..].starts_with("pub fn answer_connection("), "emitted by answer_connection only");
        let runtime = include_str!("../../../ferrum-agent/src/runtime.rs");
        assert_eq!(runtime.matches("RuntimeEvent::ConnectionAnswered {").count(), 0, "runtime.rs never emits it");
    }

    /// The commands that answer a card for a test are test-only (a window
    /// that is not a scripted test never registers them, so no keybinding reaches them).
    #[test]
    fn the_card_answering_test_commands_are_test_only() {
        let src = include_str!("../agent/mod.rs");
        for id in ["agent.test.answer", "agent.test.typeConfirm", "agent.test.skewClock"] {
            let at = src.find(&format!("Command::new(\"{id}\"")).unwrap_or_else(|| panic!("{id} is registered"));
            let rest = &src[at..];
            let end = rest.find("c.register(").unwrap_or(rest.len());
            assert!(rest[..end].contains(".test_only()"), "{id} is test-only");
        }
    }

    /// A card's words and its mark come from one classification: for every code a
    /// decided write can carry, "not sent" is the cross, "could not confirm" or "its answer could
    /// not be used" the warning, the sent label the check; never one without the other.
    #[test]
    fn a_cards_words_and_mark_agree_for_every_code() {
        use super::super::hub::End;
        use ferrum_vault::hub_tools::ToolCode::*;
        let codes: Vec<String> = [UnknownConnection, OffInThisFolder, NoKeys, VaultLocked, NotAllowed, BadPath, BadHeader, BadRequest, SecretInRequest, Denied, ReadOnlyMode, RateLimited, TooLarge, UnsupportedEncoding, Timeout, ConnectFailed, ConnectionLost, TlsFailed, Cancelled, PlanTooLarge, UnknownPlan, PlanChanged]
            .iter()
            .map(|c| c.as_str().to_string())
            .chain(["refused".to_string(), "zz-new-code".to_string()])
            .collect();
        let gone = ferrum_vault::service::NOT_WAITING;
        for (code, message) in codes.iter().map(|c| (c.as_str(), "m")).chain([("cancelled", gone)]) {
            let r = Ok(Outcome::Hub(HubReply::Error { code: code.into(), message: message.into() }));
            let (label, end) = (decided_label(&Choice::AllowOnce, true, &r), decided_end(true, &r));
            let unsure = label.contains("could not confirm") || label.contains("its answer could not be used");
            let not_sent = label.contains("not sent");
            assert!(unsure != not_sent, "{code}: {label}");
            assert_eq!(end, if unsure { End::Unsure } else { End::Cross }, "{code}: {label}");
        }
        let ok = Ok(Outcome::Hub(HubReply::Result(serde_json::json!({"status": 201}))));
        assert_eq!((decided_label(&Choice::AllowOnce, true, &ok), decided_end(true, &ok)), (SENT.to_string(), End::Check));
    }

    /// An allow on its way warns only for a write (it may be applied); a read on its
    /// way gets the static dot; a Deny is the cross (None).
    #[test]
    fn only_a_write_on_its_way_warns() {
        use super::super::hub::End;
        let mut f = facts();
        f.write = true;
        let w = card_of(&f, "Claude Code", "7");
        f.write = false;
        let r = card_of(&f, "Claude Code", "7");
        assert_eq!(answered_end(&w, &Choice::AllowOnce), Some(End::Unsure));
        assert_eq!(answered_end(&r, &Choice::AllowOnce), Some(End::Pending));
        assert_eq!(answered_end(&r, &Choice::Deny), None);
    }

    /// The last line of "Always Allow" of a path says what became of the rule on every ending,
    /// and never "once" for a rule that was added.
    #[test]
    fn an_ended_always_allow_of_a_path_says_what_became_of_the_rule() {
        let e = |code: &str, message: &str| -> Result<Outcome, Failure> { Ok(Outcome::Hub(HubReply::Error { code: code.into(), message: message.into() })) };
        let ok: Result<Outcome, Failure> = Ok(Outcome::Hub(HubReply::Result(serde_json::json!({"status": 200}))));
        let label = |r: &Result<Outcome, Failure>, added: Option<bool>| with_path_rule(&decided_label(&Choice::AllowPathAlways, false, r), added);
        assert_eq!(label(&ok, Some(true)), "Allowed and sent; path rule added");
        assert_eq!(label(&ok, Some(false)), "Allowed once and sent; the path rule was not added");
        assert_eq!(label(&ok, None), "Allowed once and sent; Ferrum could not confirm whether the path rule was added");
        let endings = [
            e("connect_failed", "m"), e("connection_lost", "m"), e("timeout", "m"), e("tls_failed", "m"), e("cancelled", "the call was cancelled"),
            e("cancelled", ferrum_vault::service::NOT_WAITING), e("denied", "m"), e("vault_locked", "m"), e("rate_limited", "m"), e("too_large", "m"), e("something_new", "m"),
            Err(Failure { code: ferrum_vault::service::FailureCode::Gone, message: "m".into() }),
        ];
        for r in &endings {
            let added = label(r, Some(true));
            assert!(added.ends_with("; path rule added") && added.starts_with("Allowed") && !added.contains("once") && !added.contains("not added"), "{added}");
            let not = label(r, Some(false));
            assert!(not.ends_with("; the path rule was not added") && not.starts_with("Allowed once"), "{not}");
            assert_eq!(added.matches("path rule").count(), 1, "{added}");
            // what became of the request is said as for Allow Once
            let once = decided_label(&Choice::AllowOnce, false, r);
            assert_eq!(not, format!("{once}; the path rule was not added"));
            assert_eq!(added, format!("Allowed{}; path rule added", once.strip_prefix("Allowed once").unwrap()));
        }
        assert_eq!(label(&e("connect_failed", "m"), Some(true)), "Allowed; the connection failed, and Ferrum could not confirm whether it was sent (connect_failed); path rule added");
        // a decision that never reached the service added nothing
        assert_eq!(not_sent_label(&Choice::AllowPathAlways), "Allowed once, but not sent (the request ended in Ferrum); the path rule was not added");
        assert_eq!(not_sent_label(&Choice::AllowOnce), "Allowed once, but not sent (the request ended in Ferrum)");
    }

    #[test]
    fn a_read_the_path_rules_make_ask_says_why_and_names_the_rule_it_offers() {
        use ferrum_vault::service::PathOffer;
        let mut f = facts();
        (f.write, f.method, f.body, f.body_bytes) = (false, "GET".into(), None, 0);
        f.path_rule = Some(PathRuleAsk::RuleAsks);
        let c = card_of(&f, "Claude Code", "7");
        assert!(c.facts.iter().any(|x| x == PATH_RULE_ASKS) && !c.facts.iter().any(|x| x == NO_PATH_RULE), "{:?}", c.facts);
        assert_eq!((c.allow_path.clone(), c.reads_grant_label.clone()), (None, None));
        assert_eq!(decision_of(&Choice::AllowPathAlways, &c), None, "not on a card that does not offer it");
        f.path_rule = Some(PathRuleAsk::NoRuleAllows);
        let c = card_of(&f, "Claude Code", "7");
        assert!(c.facts.iter().any(|x| x == NO_PATH_RULE), "{:?}", c.facts);
        assert!(!c.facts.iter().any(|x| x.starts_with("Always Allow adds") || x == ALSO_ALLOWS), "{:?}", c.facts);
        assert_eq!(c.allow_path, None);
        // the rule the service offers, whole, and what else it allows
        f.allow_path = Some(PathOffer { method: "GET".into(), pattern: "/customers/*".into(), environments: false, projects: false });
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(c.allow_path, Some(("GET".into(), "/customers/*".into())));
        let adds = format!("Always Allow adds this path rule to {}: allow GET /customers/*", f.template);
        let at = c.facts.iter().position(|x| *x == adds).unwrap_or_else(|| panic!("{:?}", c.facts));
        assert_eq!(c.facts[at + 1], ALSO_ALLOWS);
        assert_eq!(c.facts[at - 1], NO_PATH_RULE);
        assert_eq!(fact_place(&adds), FactPlace::Facts);
        assert_eq!(decision_of(&Choice::AllowPathAlways, &c), Some(CardDecision::AllowPathAlways));
        assert_eq!(answered_label(&c, &Choice::AllowPathAlways).as_deref(), Some("Allowing this path: sending\u{2026}"));
        // a pattern without a wildcard allows that path only
        f.allow_path = Some(PathOffer { method: "HEAD".into(), pattern: "/reports/daily".into(), environments: false, projects: false });
        let c = card_of(&f, "Claude Code", "7");
        assert!(c.facts.iter().any(|x| x.ends_with(": allow HEAD /reports/daily")) && !c.facts.iter().any(|x| x == ALSO_ALLOWS), "{:?}", c.facts);
        // a key with more than one environment or project: the line says the rule is for all of them
        for (environments, projects, to) in [(true, false, "every environment of catalogs"), (false, true, "every project of catalogs"), (true, true, "every environment and project of catalogs")] {
            f.allow_path = Some(PathOffer { method: "GET".into(), pattern: "/customers/*".into(), environments, projects });
            let c = card_of(&f, "Claude Code", "7");
            let adds = format!("Always Allow adds this path rule to {to}: allow GET /customers/*");
            assert!(c.facts.contains(&adds), "{adds}: {:?}", c.facts);
            assert_eq!(c.facts.iter().filter(|x| x.starts_with("Always Allow adds")).count(), 1);
            assert_eq!(c.allow_path, Some(("GET".into(), "/customers/*".into())), "the button is the same");
        }
        f.allow_path = Some(PathOffer { method: "HEAD".into(), pattern: "/reports/daily".into(), environments: false, projects: false });
        // never rendered where it may not be offered, whatever the facts hold
        let offered = f.clone();
        let changes: [fn(&mut CardFacts); 6] = [|f: &mut CardFacts| f.write = true, |f: &mut CardFacts| f.deletes = true, |f: &mut CardFacts| f.protected = true, |f: &mut CardFacts| f.path_rule = Some(PathRuleAsk::RuleAsks), |f: &mut CardFacts| f.path_rule = None, |f: &mut CardFacts| {
            f.budget = Some(ferrum_vault::service::Budget { used: 1, per_day: 1, more: 1 })
        }];
        for change in changes {
            let mut f = offered.clone();
            change(&mut f);
            let c = card_of(&f, "Claude Code", "7");
            assert_eq!(c.allow_path, None, "{f:?}");
            assert!(!c.facts.iter().any(|x| x.starts_with("Always Allow adds") || x == ALSO_ALLOWS), "{:?}", c.facts);
            assert_eq!(decision_of(&Choice::AllowPathAlways, &c), None);
        }
    }
}
