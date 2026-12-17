//! Chat history: the past chats of ONE folder, read from the
//! agents' own stores, bounded and read-only, plus Ferrum's own index of the chats it
//! started.
//!
//! * [`claude`]: Claude Code's session store, `<claude dir>/projects/<encoded folder>/`
//!   `<uuid>.jsonl` (the folder's path with every character that is not an ASCII letter or
//!   digit replaced by `-`, checked against the directories on this machine). Listing reads
//!   only metadata and the first and last [`claude::EDGE_BYTES`] of the newest
//!   [`LIST_MAX`] files; a transcript reads at most [`claude::READ_MAX`] (the newest part).
//!   Symbolic links are never followed; a line whose `cwd` names another folder makes the
//!   file someone else's (skipped; a Windows `cwd` is compared in any letter case and
//!   separator). Sessions started outside Ferrum (`claude` in a terminal) are listed alike.
//! * [`codex`]: the shapes of Codex's `thread/list` / `thread/read` answers (asked through
//!   the Codex bridge, `_ferrum/history`), turned into the same [`Summary`] / [`Transcript`].
//! * [`index`]: Ferrum's own index in its state folder (owner-only file): chats Ferrum
//!   started (session id, agent, folder, title, times), user renames, hidden entries and
//!   the chat each folder had open (reopened after a restart).
//! * [`ops`]: list / read / trash as JSON requests: run in-process for a local folder and by
//!   `ferrum-server` for a folder inside a WSL distribution (`AgentHistory`).
//!
//! Nothing here runs on its own: no thread, no timer.

pub mod claude;
pub mod codex;
pub mod index;
pub mod ops;

use serde_json::{Value, json};

/// The agent ids of the built-in agents (registry ids).
pub const CLAUDE: &str = "claude-code";
pub const CODEX: &str = "codex";

/// At most this many past chats per source.
pub const LIST_MAX: usize = 100;
/// At most this many transcript items are kept from a store (the newest).
pub const ITEMS_MAX: usize = 4000;
/// A shown title is at most this many characters.
pub const TITLE_MAX: usize = 120;
/// The longest id the index keeps (bytes; [`valid_id`]).
pub const ID_MAX: usize = 128;
/// A shown message or tool output is at most this many bytes.
pub const TEXT_MAX: usize = 64 * 1024;

/// One past chat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Registry id of the agent ([`CLAUDE`], [`CODEX`], ...).
    pub agent: String,
    /// The name the agent had when the chat was used (see `index::Entry::agent_name`).
    /// Untrusted text from a file: pass through `policy::reveal` (or `mark::mark_for`)
    /// before painting, i.e. use [`Summary::agent_name_shown`]; never paint raw.
    pub agent_name: Option<String>,
    /// The agent's session id (Claude Code session uuid, Codex thread id).
    pub id: String,
    /// The agent's session title, else the first user message (one line, capped).
    pub title: String,
    /// Unix milliseconds (0 = unknown).
    pub created_ms: i64,
    pub updated_ms: i64,
    /// User messages, when that was cheap to count.
    pub messages: Option<u32>,
}

impl Summary {
    /// The stored agent name made safe to paint (control, bidirectional and invisible
    /// characters shown as escapes). Every painter uses this, never the raw field.
    pub fn agent_name_shown(&self) -> Option<String> {
        self.agent_name.as_deref().map(crate::policy::reveal)
    }

    pub fn to_json(&self) -> Value {
        json!({ "agent": self.agent, "id": self.id, "title": self.title, "created": self.created_ms, "updated": self.updated_ms, "messages": self.messages })
    }

    pub fn from_json(v: &Value) -> Option<Summary> {
        Some(Summary {
            agent: v.get("agent")?.as_str()?.to_string(),
            agent_name: None,
            id: v.get("id")?.as_str()?.to_string(),
            title: v.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
            created_ms: v.get("created").and_then(Value::as_i64).unwrap_or(0),
            updated_ms: v.get("updated").and_then(Value::as_i64).unwrap_or(0),
            messages: v.get("messages").and_then(Value::as_u64).map(|n| n.min(u32::MAX as u64) as u32),
        })
    }
}

/// A source's past chats and what it could not read (shown as notes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub items: Vec<Summary>,
    pub notes: Vec<String>,
}

impl Listing {
    pub fn to_json(&self) -> Value {
        json!({ "items": self.items.iter().map(Summary::to_json).collect::<Vec<_>>(), "notes": self.notes })
    }

    pub fn from_json(v: &Value) -> Listing {
        Listing {
            items: v.get("items").and_then(Value::as_array).map(|a| a.iter().take(LIST_MAX * 2).filter_map(Summary::from_json).collect()).unwrap_or_default(),
            notes: v.get("notes").and_then(Value::as_array).map(|a| a.iter().take(16).filter_map(|n| n.as_str().map(|s| cap(s, 400))).collect()).unwrap_or_default(),
        }
    }
}

/// One item of a past chat's transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    User(String),
    Agent(String),
    Thought(String),
    /// A tool call: id, title, the agent's own tool name (`mcp__ferrum__fetch`; empty when the
    /// store has none: what tells a Vault call's row apart), ACP
    /// kind (`read`, `edit`, `execute`, ...), status (`completed` / `failed`), output text (capped).
    Tool { id: String, title: String, name: String, kind: String, status: String, output: String },
}

impl Item {
    pub fn to_json(&self) -> Value {
        match self {
            Item::User(t) => json!({ "t": "user", "text": t }),
            Item::Agent(t) => json!({ "t": "agent", "text": t }),
            Item::Thought(t) => json!({ "t": "thought", "text": t }),
            Item::Tool { id, title, name, kind, status, output } => json!({ "t": "tool", "id": id, "title": title, "name": name, "kind": kind, "status": status, "output": output }),
        }
    }

    pub fn from_json(v: &Value) -> Option<Item> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(|s| cap(s, TEXT_MAX)).unwrap_or_default();
        Some(match v.get("t")?.as_str()? {
            "user" => Item::User(s("text")),
            "agent" => Item::Agent(s("text")),
            "thought" => Item::Thought(s("text")),
            "tool" => Item::Tool { id: cap(&s("id"), 200), title: cap(&s("title"), 400), name: cap(&s("name"), 200), kind: cap(&s("kind"), 32), status: cap(&s("status"), 32), output: s("output") },
            _ => return None,
        })
    }
}

/// A past chat's transcript as the agent's store has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Transcript {
    pub items: Vec<Item>,
    /// What was left out (older part of a huge file, unreadable lines).
    pub notes: Vec<String>,
    pub title: Option<String>,
}

impl Transcript {
    pub fn to_json(&self) -> Value {
        json!({ "items": self.items.iter().map(Item::to_json).collect::<Vec<_>>(), "notes": self.notes, "title": self.title })
    }

    pub fn from_json(v: &Value) -> Transcript {
        Transcript {
            items: v.get("items").and_then(Value::as_array).map(|a| a.iter().take(ITEMS_MAX).filter_map(Item::from_json).collect()).unwrap_or_default(),
            notes: v.get("notes").and_then(Value::as_array).map(|a| a.iter().take(16).filter_map(|n| n.as_str().map(|s| cap(s, 400))).collect()).unwrap_or_default(),
            title: v.get("title").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)),
        }
    }

    /// Keep the newest [`ITEMS_MAX`] items (a note says how many older ones were left out).
    pub fn bound(&mut self) {
        if self.items.len() > ITEMS_MAX {
            let cut = self.items.len() - ITEMS_MAX;
            self.items.drain(..cut);
            self.notes.push(format!("{cut} older items are not shown."));
        }
    }
}

/// At most `max` bytes of `s`, cut at a character boundary.
pub fn cap(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\u{2026}", &s[..end])
}

/// One line of at most `max` characters (whitespace runs collapsed).
pub fn one_line(s: &str, max: usize) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max {
        return joined;
    }
    let mut t: String = joined.chars().take(max.saturating_sub(1)).collect();
    t.push('\u{2026}');
    t
}

/// A session id an agent store may use as a file name / argument: 1-128 characters of
/// ASCII letters, digits, `-` and `_` (Claude Code uuids, Codex thread ids).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= ID_MAX && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A Claude Code session id: a lowercase / uppercase hex uuid (8-4-4-4-12).
pub fn is_uuid(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    parts.len() == 5 && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Unix milliseconds of an RFC 3339 / ISO 8601 UTC timestamp (`2026-11-26T10:20:30.123Z`,
/// also with an offset). `None` when it is not one.
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut rest = &s[19..];
    let mut ms = 0i64;
    if let Some(f) = rest.strip_prefix('.') {
        let digits: String = f.chars().take_while(char::is_ascii_digit).collect();
        rest = &f[digits.len()..];
        let d3: String = digits.chars().chain("000".chars()).take(3).collect();
        ms = d3.parse().ok()?;
    }
    let off_min = match rest {
        "" | "Z" | "z" => 0,
        r if (r.starts_with('+') || r.starts_with('-')) && r.len() >= 6 => {
            let sign = if r.starts_with('-') { -1 } else { 1 };
            let hh: i64 = r.get(1..3)?.parse().ok()?;
            let mm: i64 = r.get(4..6)?.parse().ok()?;
            sign * (hh * 60 + mm)
        }
        _ => return None,
    };
    let days = crate::routines::tz::days_from_civil(y, mo as u32, d as u32);
    Some((((days * 24 + h) * 60 + mi - off_min) * 60 + se) * 1000 + ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_times() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parse_iso_ms("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_iso_ms("2026-11-26T10:20:30.123Z"), Some(1_795_688_430_123));
        assert_eq!(parse_iso_ms("nope"), None);
        assert_eq!(parse_iso_ms("2026-13-01T00:00:00Z"), None);
    }

    #[test]
    fn ids_and_lines() {
        assert!(is_uuid("7318a6b2-839f-4cfd-a3b3-bad96d9f7b71"));
        assert!(!is_uuid("7318a6b2-839f-4cfd-a3b3-bad96d9f7b7"));
        assert!(!is_uuid("../../etc/passwd"));
        assert!(valid_id("019a0000-0000-7000-8000-000000000001"));
        assert!(!valid_id("a/b") && !valid_id("") && !valid_id("--resume x"));
        assert_eq!(one_line("  a \n b\tc ", 10), "a b c");
        assert_eq!(one_line("abcdefghijk", 5), "abcd\u{2026}");
        assert_eq!(cap("héllo", 2), "h\u{2026}");
    }

    #[test]
    fn json_round_trips() {
        let s = Summary { agent: CLAUDE.into(), agent_name: None, id: "x".into(), title: "T".into(), created_ms: 1, updated_ms: 2, messages: Some(3) };
        assert_eq!(Summary::from_json(&s.to_json()), Some(s));
        let t = Transcript {
            items: vec![Item::User("hi".into()), Item::Tool { id: "1".into(), title: "Run ls".into(), name: "Bash".into(), kind: "execute".into(), status: "completed".into(), output: "a".into() }],
            notes: vec!["n".into()],
            title: Some("T".into()),
        };
        assert_eq!(Transcript::from_json(&t.to_json()), t);
    }
}
