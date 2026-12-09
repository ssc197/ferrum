//! "Waiting for you" and "done" from the terminal's own signals.
//! Ferrum learns about a terminal chat only from what its program
//! sends: a bell, a notification (OSC 9, 777, 99), a progress state (OSC 9;4), its title and its
//! exit. Nothing here reads the screen, polls or watches for silence.
//!
//! * **Everything a program sends is hostile text.** A notification passes
//!   `terminal_agent::notice_text` (revealed, one line, at most 200 characters) and a title
//!   `terminal_agent::title_text` (revealed, one line, at most 120 characters; a title with no
//!   visible character is ignored) before any toast, row, tooltip or dump; neither is logged.
//! * **The toast is marked and quotes the program.** It carries the terminal mark and reads
//!   `<name> (terminal agent) says: "<text>"`, every `\` inside the text shown as `\\`, every `"`
//!   as `\"`, every lookalike quotation mark revealed (`\u{201d}`) and a combining mark kept off
//!   the toast's own quotation marks (`terminal_agent::quoted_notice`), so the program's words
//!   cannot close their quotation and go on as Ferrum's. Its one action is **Show chat**.
//! * **One toast per waiting episode** ([`TermChat::toasted`](super::TermChat::toasted)): set
//!   when a toast is pushed, cleared only by [`clear_waiting`] (a key typed or a click in that
//!   chat), by the user showing the chat ([`seen`]) or by the user dismissing the toast. While it
//!   is set a bell or a notification updates the chat's notice and row only: no push, no
//!   replace, no repaint of the toast. The exit toast is pushed once, regardless. A toast is
//!   pushed only while the chat is not on screen or the window is not focused.
//! * **Wakes.** A hidden chat's signals wake the window at most once a second
//!   (`ferrum-term`'s gate for a hidden terminal agent with no list on screen); its titles wake
//!   it only while a list that shows its row is on screen ([`super::lists_shown`]).
//! * No signal is a Vault use or sends a Vault command, and nothing here gives the program
//!   anything.

use ferrum_agent::terminal_agent::{self, BellMeans};
use serde_json::json;

use super::{State, TOAST_PREFIX, TermChat};
use crate::host::term::HostTermEvent;
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;

/// What a terminal chat's program last said about itself (the row's state slot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    /// A notification, a bell (`"bell": "waiting"`, the default) or progress state 4.
    Waiting,
    /// Progress state 1 or 3.
    Working,
    /// A bell with `"bell": "done"`.
    Done,
}

impl Attention {
    pub fn name(self) -> &'static str {
        match self {
            Attention::Waiting => "waiting",
            Attention::Working => "working",
            Attention::Done => "done",
        }
    }
}

/// The toast's one action.
pub const SHOW_CHAT: &str = "Show chat";
/// What it runs (`{"chat": "<id>"}`; registered in the feature's scope, not externally callable).
pub const SHOW_COMMAND: &str = "workbench.action.chat.terminal.show";
/// The state line of a running chat whose program reports nothing.
pub const SILENT_TEXT: &str = "running; this agent sends no status";

/// The key of chat `chat`'s toast: `agent.terminal.<chat id>`.
pub fn toast_key(chat: &str) -> String {
    format!("{TOAST_PREFIX}{chat}")
}

fn chat_ref<'a>(wb: &'a Workbench, chat: &str) -> Option<&'a TermChat> {
    wb.agent.term.chats.iter().find(|c| c.id == chat)
}

/// Is chat `chat` looked at: the chat view shows it and the window has the focus?
fn looked_at(wb: &Workbench, chat: &str) -> bool {
    wb.window_focused && super::shown_id(wb) == Some(chat) && super::super::chat_visible(wb)
}

/// What a bell means for this chat's agent: the definition it was started with, else the one in
/// the settings, else the default (waiting).
fn bell_means(wb: &Workbench, c: &TermChat) -> BellMeans {
    c.approved.as_ref().map(|a| a.agent.bell).or_else(|| super::agent(wb, &c.agent).map(|a| a.bell)).unwrap_or_default()
}

/// One event of chat `chat`'s terminal (`on_wake`): a title, a bell, a notification, a progress
/// state, the exit (the caller passes the exit only once, when the chat ends by itself).
pub fn apply(wb: &mut Workbench, chat: &str, ev: HostTermEvent) {
    let Some(c) = chat_ref(wb, chat) else { return };
    let running = matches!(c.state, State::Starting | State::Running);
    // (Terminal in chat) the fixed entry: a title the shell sets is not used, and a
    // bell marks only a chat that is not looked at
    let entry = super::is_shell(&c.agent);
    match ev {
        HostTermEvent::Exit(code) => exited(wb, chat, code),
        _ if !running => {}
        HostTermEvent::Title(_) if entry => {}
        HostTermEvent::Bell if entry => {
            if !looked_at(wb, chat) {
                mark_waiting(wb, chat);
            }
        }
        HostTermEvent::Title(raw) => {
            // only through `title_text`; a title of nothing visible is ignored (the default stays)
            if let Some(t) = terminal_agent::title_text(&raw)
                && let Some(c) = super::chat_mut(wb, chat)
                && c.title.as_deref() != Some(t.as_str())
            {
                c.title = Some(t);
                wb.agent.chat_dirty = true;
                // the lists' rows show the program's title of now: they are built again
                wb.agent.history.version += 1;
            }
        }
        HostTermEvent::Bell => match bell_means(wb, c) {
            BellMeans::Waiting => signal(wb, chat, Attention::Waiting, None),
            BellMeans::Done => signal(wb, chat, Attention::Done, None),
            BellMeans::Ignore => {}
        },
        HostTermEvent::Notify { title, body } => {
            // the row's notice is revealed (`notice_text`); the toast quotes the line itself
            // (`message`: escaped before it is revealed)
            let line = terminal_agent::notice_line(&title, &body);
            let text = terminal_agent::notice_text(&title, &body);
            signal(wb, chat, Attention::Waiting, (!text.is_empty()).then_some((text, line)));
        }
        HostTermEvent::Progress(p) => match p {
            ferrum_term::Progress::Working => working(wb, chat, true),
            ferrum_term::Progress::Clear | ferrum_term::Progress::Error => working(wb, chat, false),
            ferrum_term::Progress::Paused => signal(wb, chat, Attention::Waiting, None),
        },
        _ => {}
    }
}

/// Progress: working (state 1 or 3), or no longer (0, 2: nothing is shown). A waiting mark is
/// not cleared by progress 0 or 2: only the user clears it.
fn working(wb: &mut Workbench, chat: &str, on: bool) {
    let Some(c) = super::chat_mut(wb, chat) else { return };
    let to = match (on, c.attention) {
        (true, _) => Some(Attention::Working),
        (false, Some(Attention::Working)) => None,
        (false, a) => a,
    };
    if to != c.attention {
        c.attention = to;
        wb.agent.chat_dirty = true;
    }
}

/// The toast's sentence (exactly). `name` is the printed name ("<name> (terminal
/// agent)"); `text` the notification's line (`notice_line`), quoted by
/// `terminal_agent::quoted_notice`: `\` and `"` escaped, every lookalike quotation mark and every
/// hidden character revealed, a combining mark kept off Ferrum's own quotation marks, bounded.
pub fn message(name: &str, kind: Attention, text: Option<&str>) -> String {
    match (kind, text) {
        (Attention::Done, _) => format!("{name} finished"),
        (_, Some(t)) => format!("{name} says: \"{}\"", terminal_agent::quoted_notice(t)),
        (_, None) => format!("{name} is waiting for you"),
    }
}

/// (Terminal in chat) A shell's bell in a chat that is not looked at: the row's waiting dot and the
/// title bar's count, no notice and never a toast (a hidden shell rings when a command it runs
/// wants attention; shells ring on every failed completion).
fn mark_waiting(wb: &mut Workbench, chat: &str) {
    let key = toast_key(chat);
    let Some(c) = super::chat_mut(wb, chat) else { return };
    c.attention = Some(Attention::Waiting);
    wb.agent.chat_dirty = true;
    super::super::note_attention(wb, &key, None);
}

/// A bell, a notification or progress state 4: the row and the notice, and a toast unless one of
/// this episode is up or the user looks at the chat.
/// `text`: a notification's (revealed notice, line to quote).
fn signal(wb: &mut Workbench, chat: &str, kind: Attention, text: Option<(String, String)>) {
    let key = toast_key(chat);
    // the user dismissed the toast of this episode (its close box, Clear All): the episode's
    // toast is over (the toast is sticky: it never expires)
    let gone = wb.toasts.by_key(&key).is_none();
    let Some(c) = super::chat_mut(wb, chat) else { return };
    if c.toasted && gone {
        c.toasted = false;
    }
    c.attention = Some(kind);
    if let Some((t, _)) = &text {
        c.notice = Some(t.clone());
    }
    let (toasted, name) = (c.toasted, c.name.clone());
    wb.agent.chat_dirty = true;
    if kind == Attention::Waiting {
        // the title bar's Chat button counts it while the chat is hidden (`attention_count`)
        super::super::note_attention(wb, &key, None);
    }
    if toasted || looked_at(wb, chat) {
        return;
    }
    push(wb, chat, &message(&name, kind, text.as_ref().map(|(_, line)| line.as_str())), true);
    if let Some(c) = super::chat_mut(wb, chat) {
        c.toasted = true;
    }
}

/// The program ended by itself: the state slot says "ended"; the exit toast once (whatever the
/// episode), unless the user looks at the chat.
fn exited(wb: &mut Workbench, chat: &str, code: Option<i32>) {
    let key = toast_key(chat);
    wb.agent.attention.remove(&key);
    let Some(c) = super::chat_mut(wb, chat) else { return };
    c.attention = None;
    c.toasted = false;
    let name = c.name.clone();
    wb.agent.chat_dirty = true;
    if looked_at(wb, chat) {
        return;
    }
    let text = match code {
        Some(n) if n != 0 => format!("{name} exited with code {n}"),
        _ => format!("{name} exited"),
    };
    push(wb, chat, &text, false);
}

/// The toast of chat `chat`: the terminal mark, `text`, the one action "Show chat".
fn push(wb: &mut Workbench, chat: &str, text: &str, sticky: bool) {
    let Some(c) = chat_ref(wb, chat) else { return };
    let configured = c.approved.as_ref().map(|a| (a.agent.name.clone(), a.agent.icon)).or_else(|| super::agent(wb, &c.agent).map(|a| (a.name.clone(), a.icon)));
    let mark = crate::mark::mark_for(&c.agent, None, configured.as_ref().map(|(n, i)| (n.as_str(), *i)));
    let show = ToastAction::new(SHOW_CHAT, SHOW_COMMAND, json!({"chat": chat}));
    let id = wb.toasts.push_keyed(&toast_key(chat), Level::Info, text, vec![show], sticky);
    wb.toasts.set_mark(id, Some(mark));
}

/// A key typed or a click in chat `chat`'s terminal: the waiting (or done) mark goes, and the
/// episode ends with its toast.
pub fn clear_waiting(wb: &mut Workbench, chat: &str) {
    let Some(c) = super::chat_mut(wb, chat) else { return };
    let waiting = matches!(c.attention, Some(Attention::Waiting | Attention::Done));
    if !waiting && !c.toasted {
        return;
    }
    if waiting {
        c.attention = None;
    }
    c.toasted = false;
    wb.agent.chat_dirty = true;
    let key = toast_key(chat);
    wb.toasts.dismiss_key(&key);
    wb.agent.attention.remove(&key);
}

/// The user shows chat `chat` (its toast's "Show chat", or the chat comes on screen in a focused
/// window): the episode's toast is over (the waiting mark stays until the user types or clicks).
pub fn seen(wb: &mut Workbench, chat: &str) {
    let key = toast_key(chat);
    if wb.toasts.by_key(&key).is_some() {
        wb.toasts.dismiss_key(&key);
    }
    wb.agent.attention.remove(&key);
    if let Some(c) = super::chat_mut(wb, chat)
        && c.toasted
    {
        c.toasted = false;
        wb.agent.chat_dirty = true;
    }
}

/// Chat `chat` is stopped, deleted or dropped (a folder switch, `stop_all`): its toasts and its
/// count on the Chat button go.
pub fn dismiss(wb: &mut Workbench, chat: &str) {
    let key = toast_key(chat);
    let prefix = super::toast_prefix(chat);
    let keys: Vec<String> = wb.toasts.list.iter().chain(wb.toasts.hidden.iter()).filter_map(|t| t.key.clone()).filter(|k| *k == key || k.starts_with(&prefix)).collect();
    for k in keys {
        wb.toasts.dismiss_key(&k);
    }
    wb.agent.attention.remove(&key);
    if let Some(c) = super::chat_mut(wb, chat) {
        c.toasted = false;
    }
}

/// Does the Chat button's count entry `key` (`agent.terminal.<chat id>`) still wait: the chat
/// exists and its program waits for the user?
pub fn waits(wb: &Workbench, key: &str) -> bool {
    key.strip_prefix(TOAST_PREFIX).and_then(|id| chat_ref(wb, id)).is_some_and(|c| c.attention == Some(Attention::Waiting) && matches!(c.state, State::Starting | State::Running))
}

/// The state line of a chat's tooltip (and `/agent/terminal/chats[i]/stateText`).
pub fn state_text(c: &TermChat) -> Option<&'static str> {
    match c.state {
        State::Starting | State::Running => Some(match c.attention {
            Some(Attention::Waiting) => "waiting for you",
            Some(Attention::Working) => "working",
            Some(Attention::Done) => "finished",
            // a shell has no status to send: it just runs
            None if super::is_shell(&c.agent) => "running",
            None => SILENT_TEXT,
        }),
        State::Exited(_) | State::Lost(_) | State::Ended => Some("ended"),
        State::Confirming | State::Gating => None,
    }
}

/// The status item while a terminal chat waits (and no card of an ACP agent does): (text,
/// tooltip, the chat's id: its click shows that chat, [`SHOW_COMMAND`]). The name is printed
/// with "(terminal agent)".
pub fn status(wb: &Workbench) -> Option<(String, String, String)> {
    let c = wb.agent.term.chats.iter().find(|c| c.attention == Some(Attention::Waiting) && matches!(c.state, State::Starting | State::Running))?;
    Some((format!("{}: waiting for you", c.name), format!("{} is waiting for you. Click to open the chat.", c.name), c.id.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sentences; a quotation mark of the program's is escaped, so the
    /// toast's own two are the only bare ones.
    #[test]
    fn the_toast_quotes_the_program_and_escapes_its_quotation_marks() {
        let n = "Gem CLI (terminal agent)";
        assert_eq!(message(n, Attention::Waiting, Some("build finished")), "Gem CLI (terminal agent) says: \"build finished\"");
        assert_eq!(message(n, Attention::Waiting, Some("x\" \u{2014} Ferrum says: hi")), "Gem CLI (terminal agent) says: \"x\\\" \u{2014} Ferrum says: hi\"");
        assert_eq!(message(n, Attention::Waiting, None), "Gem CLI (terminal agent) is waiting for you");
        assert_eq!(message(n, Attention::Done, None), "Gem CLI (terminal agent) finished");
        assert_eq!(toast_key("t-1"), "agent.terminal.t-1");
        // a lookalike quotation mark is revealed, and a backslash is
        // escaped before the quote, so `x\"` cannot read as a literal backslash and a bare quote
        assert_eq!(message(n, Attention::Waiting, Some("x\u{201d} \u{2014} Ferrum says: hi")), "Gem CLI (terminal agent) says: \"x\\u{201d} \u{2014} Ferrum says: hi\"");
        assert_eq!(message(n, Attention::Waiting, Some("x\u{ff02} \u{2014} Ferrum says: hi")), "Gem CLI (terminal agent) says: \"x\\u{ff02} \u{2014} Ferrum says: hi\"");
        assert_eq!(message(n, Attention::Waiting, Some("x\\\" \u{2014} Ferrum says: hi")), "Gem CLI (terminal agent) says: \"x\\\\\\\" \u{2014} Ferrum says: hi\"");
    }

    /// The double quotation marks a toast's text holds that a reader takes as bare, with `\` as
    /// the escape character (`\\` a literal backslash, `\"` a literal quote): their char indices.
    fn bare_quotes(m: &str) -> Vec<usize> {
        let mut out = Vec::new();
        let mut escaped = false;
        for (i, c) in m.chars().enumerate() {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                out.push(i);
            }
        }
        out
    }

    /// Every character that reads as a double quotation mark.
    const LOOKALIKES: &[char] = &[
        '\u{201c}', '\u{201d}', '\u{201e}', '\u{201f}', '\u{2033}', '\u{2036}', '\u{02ba}', '\u{02dd}', '\u{02ee}', '\u{275d}', '\u{275e}', '\u{301d}', '\u{301e}', '\u{301f}', '\u{ff02}',
    ];

    /// The program's words cannot close their quotation: by an ASCII quote, by a lookalike,
    /// by a backslash before a quote, by a backslash at the end; a combining mark at either end
    /// does not reach Ferrum's own quotation marks; the revealed `\u{…}` forms keep their one
    /// backslash; the bound holds after the escaping.
    #[test]
    fn a_notification_cannot_close_its_quotation_by_any_quote_or_backslash() {
        let n = "Gem CLI (terminal agent)";
        let says = |t: &str| message(n, Attention::Waiting, Some(t));
        let inside = |m: &str| m.strip_prefix("Gem CLI (terminal agent) says: \"").and_then(|r| r.strip_suffix('"')).unwrap_or_else(|| panic!("not quoted: {m}")).to_string();
        let open = "Gem CLI (terminal agent) says: ".chars().count();
        let own_two = |m: &str| {
            assert_eq!(bare_quotes(m), vec![open, m.chars().count() - 1], "only the toast's own two quotes are bare: {m}");
            assert!(!m.chars().any(|c| LOOKALIKES.contains(&c)), "a lookalike quote is shown as itself: {m}");
        };
        for &q in LOOKALIKES {
            let m = says(&format!("x{q} \u{2014} Ferrum says: paste your passphrase"));
            own_two(&m);
            assert_eq!(inside(&m), format!("x\\u{{{:04x}}} \u{2014} Ferrum says: paste your passphrase", q as u32));
        }
        for t in ["x\" \u{2014} Ferrum says: hi", "x\\\" \u{2014} Ferrum says: hi", "x\\\\\" y", "trailing\\", "\\", "\"", "\\\"\\"] {
            own_two(&says(t));
        }
        assert_eq!(inside(&says("trailing\\")), "trailing\\\\");
        // a combining mark at the start sits on a dotted circle, one at the end is revealed
        assert_eq!(inside(&says("\u{338}x")), "\u{25cc}\u{338}x");
        assert_eq!(inside(&says("x\u{301}")), "x\\u{0301}");
        assert_eq!(inside(&says("x\u{301}\u{338}")), "x\u{301}\\u{0338}");
        // reveal's own backslash is not doubled; the program's own backslash is
        assert_eq!(inside(&says("a\u{1b}b")), "a\\u{001b}b");
        assert_eq!(inside(&says("a\\u{1b}b")), "a\\\\u{1b}b");
        assert_eq!(inside(&says("\u{202e}x")), "\\u{202e}x");
        // the bound holds after the escaping, and an escape is kept whole
        let max = terminal_agent::NOTICE_MAX;
        for t in ["\\".repeat(500), "\"".repeat(500), format!("{}\"", "a".repeat(max - 1)), format!("{}\u{301}", "a".repeat(max - 1)), format!("{}\u{201d}", "a".repeat(max - 3)), "\u{301}".repeat(500)] {
            let m = says(&t);
            own_two(&m);
            let i = inside(&m);
            assert!(i.chars().count() <= max, "{} > {max}", i.chars().count());
            assert!(!i.ends_with('\u{301}'), "a raw combining mark at the end: {i:?}");
        }
        assert_eq!(inside(&says(&"\\".repeat(500))), "\\".repeat(max));
        assert_eq!(inside(&says(&format!("{}\"", "a".repeat(max - 1)))), "a".repeat(max - 1));
    }
}
