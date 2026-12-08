//! Add key: one small form at the top of the Vault view, for a user who
//! wants "a name, an address and a key, Save, one row, then `use stage-azure` in a chat".
//!
//! * The form is [`QuickForm`], held in `VaultUi::quick` and painted by the Vault view where the
//!   template form is (one of the two is open, never both). Its boxes are the toolkit's
//!   `TextInput` (Name, Address, the second box of "Sent as") and the masked `SecretInput` (Key:
//!   bullets, no reveal, no copy, no undo). The Key box is never painted, dumped or logged in
//!   clear; the dump says only whether it is filled.
//! * **A key in the wrong box.** Name, Address and the second box are plain text; text that looks
//!   like a key ([`model::looks_like_a_key`]) is MOVED to the Key box when that is empty and the
//!   wrong box is emptied with its undo history, in the same event, so no frame ever paints it
//!   and Ctrl+Z brings nothing back. The line says so ([`KEY_MOVED`]); with a key already in the
//!   Key box the text is dropped ([`KEY_REMOVED`]). Nothing typed is ever echoed in a sentence.
//!   Text that arrives at once (a paste, 8 characters or more) is judged at once, typed text
//!   when the box is left or Save is pressed.
//! * **Save** sends one `Command::QuickAdd` (template, instance, key and the folder's switch in
//!   one vault write) after the vault is open. A refusal stays on the form with the service's
//!   fixed sentence and the key still in its masked box; success closes the form (the box is
//!   wiped as it drops) and selects the new row.
//! * **Advanced...** opens the template form on what the boxes hold (nothing is saved, the key
//!   is not carried over).
//! * **A pasted `curl` command**. Text in any plain box that
//!   [`curl::looks_like_curl`] is read by [`curl::parse`] in the input event that brought it,
//!   before any paint: the box is wiped (zeroized, undo history too), the Address box takes
//!   the base, the Key box the key (a typed key is kept), "Sent as" the scheme; the kept fixed
//!   headers (each with Remove), the example line (the Notes box) and the plain user name are
//!   in view before Save. A paste that cannot be read leaves nothing of it in any box. A
//!   pasted `GET` gives a test request: Save is "Save and test" (the `test_first` flow).
//! * **A form opened from an agent's proposal** ([`open_proposed`]): the
//!   plain boxes filled from a [`propose::Checked`] and nothing else of the agent's, the Key box
//!   never touched (a typed key is never carried into it: an open form with typed text asks
//!   first), a banner naming the agent's kind only, the address block under the Address box
//!   (the host whole, in the monospace font, read from the box as the base URL rule reads it) with the
//!   host facts of the user's own keys, no reads switch (the template always asks before reads),
//!   no test request, and the mark `proposed` on the saved template.
//! * Nothing here runs a timer: the caret is the controls' own, and the form repaints on events.

use super::form_view::FHit;
use super::{forms, send, st};
use crate::notify::Level;
use crate::quick_input::QuickItem;
use crate::secret_input::SecretInput;
use crate::view_kit::{self, Glyph};
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::ui::TextInput;
use ferrum_vault::curl;
use ferrum_vault::engine::url::parse_base;
use ferrum_vault::model::{self, Auth, LastTest, Proposed, Proposer, Reads, TestRequest};
use ferrum_vault::propose;
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::{Command, Failure, Outcome, Snapshot};
use ferrum_gfx::{Cx, Event, FontId, Key, Point, Rect, RectStyle, Scene};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use zeroize::Zeroizing;

/// The hint under the switch.
pub const READS_HINT: &str = "Agents can read through this key without asking, and what they read goes to the model. Changes always ask.";
/// Reads run without asking unless the user turns the switch off.
pub const READS_DEFAULT: bool = true;
/// A key was typed or pasted into a plain box and the Key box was empty.
pub const KEY_MOVED: &str = "That looked like a key, so it was moved to the Key box.";
/// A key was typed or pasted into a plain box and the Key box already holds one.
pub const KEY_REMOVED: &str = "That looked like a key, so it was removed. The Key box already holds one.";
/// The line under the Address box after a pasted command was read.
pub const READ_FROM_CURL: &str = "Read from the pasted command: the address, how the key is sent, and the key. The command itself was not kept.";
/// After [`READ_FROM_CURL`] when the Key box already held a key: that one stays.
pub const KEY_KEPT: &str = "The key you typed was kept.";
/// A pasted command with no key in it.
pub const NO_KEY_READ: &str = "Read from the pasted command: the address. It held no key: type it in the Key box. The command itself was not kept.";
/// A pasted command with more than one key (the first was taken).
pub const MORE_KEYS: &str = "This command holds more than one key. Add the others in Advanced.";
/// A pasted command whose headers were not all kept.
pub const DROPPED_HEADERS: &str = "Some headers of the command were not kept. Add the ones the API needs in Advanced.";
/// A pasted command with a key in its path: no example, no test.
pub const PATH_KEY: &str = "This address holds a key in its path. Ferrum cannot keep that path; type the address without it.";
/// A pasted command whose only key is one this form cannot keep (refused: nothing kept).
pub const NO_STORABLE_KEY: &str = "Ferrum cannot keep this command's key here (a cookie, a certificate or a proxy password). Type the address and the key.";
/// A pasted command whose Basic user name looks like a key AND that has a password: two keys,
/// and this form keeps one (refused: nothing kept). A key as the user name with no password
/// (`curl -u <key>:`) is read as [`Sent::BasicUser`].
pub const USER_NAME_KEY: &str = "This command sends a user name that looks like a key, and a password. Ferrum cannot keep both here; use Advanced, or type the address and the key.";
/// Under the kept fixed headers.
pub const HEADERS_HINT: &str = "Sent with every request. Agents can see these.";
/// Under the Notes box.
pub const NOTES_HINT: &str = "Agents can read this text. It must not hold a key.";
/// Key-shaped text in the Notes box: the box was wiped.
pub const NOTES_KEY: &str = "That looked like a key, so the notes were cleared. Notes must not hold a key.";
/// The Address box after typed text with white space or a curl word: it was wiped and takes no
/// text until the focus leaves it or Backspace is pressed in it.
pub const ADDRESS_LATCHED: &str = "Paste the whole command in one go, or type the address only.";
/// Notes with a piece the parser's piece rule would keep secret: Save is refused.
pub const NOTES_SUSPICIOUS: &str = "The notes hold something that looks like a key or an ID. Remove it; agents can read the notes.";
/// Save waits until what agents can see has been in view once after a paste.
pub const SCROLL_FIRST: &str = "Scroll down to see everything agents can see.";
/// The address's origin changed (or a path was added) after a paste.
pub const PASTED_DROPPED: &str = "The address changed, so the pasted command's headers and test request were dropped.";
/// The example line is cut at about this many characters.
pub const EXAMPLE_MAX: usize = 200;
/// After Save, once: what to say in a chat.
pub const SAVED: &str = "Saved. In a new chat, say: use {name} to \u{2026}";
/// Advanced... carries what was typed, never the key.
pub const KEY_NOT_CARRIED: &str = "The key was not carried over. Add it with Add Instance... after you save the template.";
/// Advanced... leaves out an address that holds a key (no part of it is said).
pub const ADDRESS_NOT_CARRIED: &str = "The address was not carried over: it holds a key.";
/// What the script-mode dump shows in place of key-shaped text in a plain box.
pub const MASK: &str = "<looks like a key>";
/// A save that needs the files reviewed first.
pub const REVIEW_FIRST: &str = "The vault's files were changed outside Ferrum. Review them first.";
/// The banner of a form opened from a proposal: the agent's kind only.
pub const PROPOSED_BY: &str = "Proposed by {agent}";
/// The banner for a kind Ferrum does not know.
pub const PROPOSED_BY_UNKNOWN: &str = "Proposed by an agent";
/// Under the banner.
pub const PROPOSED_HINT: &str = "The agent wrote the name, the address and how the key is sent. Check the address, then type the key yourself. The agent never sees it.";
/// The address block's first line.
pub const SENT_TO: &str = "Your key will be sent to";
/// Under the host.
pub const HOST_HINT: &str = "Read the host from its end: the last parts say who owns it.";
/// A host under an ending where a provider gives names to anyone (warning colour).
pub const SHARED_HOST: &str = "Anyone can create an address ending in {suffix}.";
/// No key of the user's goes to this host or one like it.
pub const NEW_HOST: &str = "None of your keys is sent to this host yet.";
/// A key of the user's goes to this very host.
pub const KNOWN_HOST: &str = "Your key {name} is sent to this host too.";
/// A look-alike of a host a key of the user's goes to (warning colour).
pub const CLOSE_HOST: &str = "This host looks like {host}, where your key {name} is sent, but it is not the same host.";
/// Another host with the same ending.
pub const SAME_ENDING: &str = "Your key {name} is sent to another host with the same ending: {host}.";
/// The name is close to a key's whose host is another.
pub const CLOSE_NAME: &str = "The name looks like your key {name}, which is sent to {host}.";
/// Under the refusal of a name that exists.
pub const NAME_TAKEN_HINT: &str = "Choose another name. A proposal cannot change a key you have.";
/// In place of the reads switch.
pub const PROPOSED_READS: &str = "Reads ask first";
/// Under [`PROPOSED_READS`].
pub const PROPOSED_READS_HINT: &str = "The first request shows you a card with the real address. You can allow reads there.";
/// The question before a proposal replaces a form with typed text.
pub const REPLACE_TITLE: &str = "Replace what you typed in Add key?";
pub const REPLACE_DETAIL: &str = "The form holds text you typed. Opening the proposal clears it, the key included.";
/// Under the header name when the key is sent after a word (`Authorization: Basic <key>`).
pub const PREFIX_LINE: &str = "Sent after the word {prefix}";
/// The address of a proposed form moved to another host: the proposal's headers went.
pub const PROPOSED_DROPPED: &str = "The host changed, so the proposed headers were dropped.";
/// Replace was pressed while a form was saving: nothing was replaced.
pub const REPLACE_SAVING: &str = "Add key is saving. Open the proposal again when the save is done.";
/// After the Save of a proposed form, once.
pub const PROPOSED_SAVED: &str = "Saved. Tell the agent: use {name}.";
/// In the details of a key set up from an agent's proposal.
pub const MARK: &str = "Set up from {agent}'s proposal on {date}. You typed the key.";
/// The same when the mark names no agent Ferrum knows or holds no date of the shape `YYYY-MM-DD`
/// (a file edited outside): none of its text is shown.
pub const MARK_UNKNOWN: &str = "Set up from an agent's proposal";
pub const PROPOSED_BY_SUFFIX: &str = ", proposed by {agent}";
/// The same for an agent Ferrum does not know.
pub const PROPOSED_BY_SUFFIX_UNKNOWN: &str = ", proposed by an agent";

/// The details line of a mark. Built from fixed texts, the label of a known agent and a date of
/// digits only; the mark's own text is never painted (it may have been edited outside).
pub fn mark_line(p: &Proposed) -> String {
    match (p.agent.label(), p.date()) {
        (Some(agent), Some(date)) => MARK.replace("{agent}", agent).replace("{date}", date),
        _ => MARK_UNKNOWN.to_string(),
    }
}

pub fn suffix_of(p: &Proposed) -> String {
    p.agent.label().map_or_else(|| PROPOSED_BY_SUFFIX_UNKNOWN.to_string(), |a| PROPOSED_BY_SUFFIX.replace("{agent}", a))
}

/// The first box of the form, what the Name box is for.
const NAME_HINT: &str = "A short name you will say to the agent, like stage-azure.";
const ADDRESS_HINT: &str = "The base address, like https://api.example.com/v1. Requests go only there.";
const KEY_HINT: &str = "Kept in the vault. Agents never see it.";
const ADDRESS_PLACEHOLDER: &str = "https://api.example.com/v1";
/// The default name of the second box.
const HEADER_DEFAULT: &str = "X-API-Key";
const PARAM_DEFAULT: &str = "api_key";

/// How the key is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Bearer,
    Basic,
    /// The key as the Basic user name, with an empty password (`curl -u <key>:`, as Stripe,
    /// Mailgun and Twilio document it): no second box, the Key box holds the key.
    BasicUser,
    Header,
    Query,
}

impl Sent {
    fn word(self) -> &'static str {
        match self {
            Sent::Bearer => "bearer",
            Sent::Basic => "basic",
            Sent::BasicUser => "basic-user",
            Sent::Header => "header",
            Sent::Query => "query",
        }
    }

    /// What the row shows.
    fn label(self) -> &'static str {
        match self {
            Sent::Bearer => "Bearer token",
            Sent::Basic => "Basic (user name and key)",
            Sent::BasicUser => "Basic (key as the user name)",
            Sent::Header => "A header",
            Sent::Query => "A query parameter",
        }
    }

    /// The label of the second box, none for a bearer token or a key as the user name.
    fn extra_label(self) -> Option<&'static str> {
        match self {
            Sent::Bearer | Sent::BasicUser => None,
            Sent::Basic => Some("User name"),
            Sent::Header => Some("Header name"),
            Sent::Query => Some("Parameter name"),
        }
    }
}

/// A control of the form, in the order of Tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Name,
    Address,
    Key,
    Sent,
    Extra,
    Notes,
    /// The Remove button of the kept fixed header at this index.
    Remove(u8),
    Folder,
    Reads,
    Save,
    Advanced,
    Cancel,
}

impl Field {
    pub fn id(self) -> &'static str {
        match self {
            Field::Name => "name",
            Field::Address => "address",
            Field::Key => "key",
            Field::Sent => "sent",
            Field::Extra => "extra",
            Field::Notes => "notes",
            Field::Remove(i) => REMOVE_IDS.get(usize::from(i)).copied().unwrap_or("header.x"),
            Field::Folder => "folder",
            Field::Reads => "reads",
            Field::Save => "save",
            Field::Advanced => "advanced",
            Field::Cancel => "cancel",
        }
    }

    fn of(id: &str) -> Option<Field> {
        if let Some(i) = REMOVE_IDS.iter().position(|r| *r == id) {
            return u8::try_from(i).ok().map(Field::Remove);
        }
        [Field::Name, Field::Address, Field::Key, Field::Sent, Field::Extra, Field::Notes, Field::Folder, Field::Reads, Field::Save, Field::Advanced, Field::Cancel].into_iter().find(|f| f.id() == id)
    }

    fn hit(self) -> FHit {
        match self {
            Field::Save => FHit::Save,
            Field::Cancel => FHit::Cancel,
            f => FHit::Row(f.id().to_string()),
        }
    }
}

/// The ids of the Remove buttons (at most [`curl::MAX_FIXED_HEADERS`] headers are kept).
const REMOVE_IDS: [&str; curl::MAX_FIXED_HEADERS] = ["header.0", "header.1", "header.2", "header.3", "header.4", "header.5", "header.6", "header.7"];

fn field_of(h: &FHit) -> Option<Field> {
    match h {
        FHit::Save => Some(Field::Save),
        FHit::Cancel => Some(Field::Cancel),
        FHit::Row(id) => Field::of(id),
        FHit::More => None,
    }
}

/// The id of the next form.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// What a form opened from a proposal keeps of it: the agent's kind (never a chat's title), the
/// day, the row it came from, and the name, address and second box as filled (to know whether
/// the user touched it).
struct ProposedForm {
    agent: Proposer,
    on: String,
    row: u64,
    /// The proposal's host (lower case): its headers go when the address leaves it.
    host: String,
    filled: (String, String, String),
}

/// An open Add key form.
pub struct QuickForm {
    id: u64,
    name: TextInput,
    address: TextInput,
    /// The user name (Basic), the header's name or the query parameter's name.
    extra: TextInput,
    key: SecretInput,
    /// Notes for the agent (a pasted command's example line first). Agents read it.
    notes: TextInput,
    /// The fixed headers a pasted command gave, by name and value, each with Remove.
    headers: Vec<(String, String)>,
    /// The test request (method, path) a pasted `GET` gave: Save is "Save and test".
    test: Option<(String, String)>,
    /// The scheme as a pasted command gave it (a header's prefix word), while "Sent as" and the
    /// second box still say the same.
    pasted: Option<Auth>,
    /// The example line put in the Notes box by the last paste (replaced by the next one while
    /// the box still holds exactly it).
    example: Option<String>,
    /// The line under the Address box after a paste, and whether it is a refusal.
    address_line: Option<(String, bool)>,
    /// A plain box that took a key or a command as typed text: wiped, and it stores no text
    /// until the focus leaves it or Backspace is pressed in it (see [`Latch`]).
    latch: Option<Latch>,
    /// The origin (lower case) the last paste read: the pasted headers and test belong to it.
    pasted_base: Option<String>,
    /// Opened from an agent's proposal: no reads switch, no test request, the mark on Save.
    proposed: Option<ProposedForm>,
    /// The host's rows as the last paint cut them by measured width: (host, room, rows).
    host_cut: Option<(String, f32, Vec<String>)>,
    /// After a paste that kept an example or headers: Save waits until the block of what
    /// agents can see was painted in view once.
    unseen: bool,
    /// The next paint scrolls the body so that block starts at its top.
    scroll_to_block: bool,
    /// The body's views (top, bottom) painted since the last paste, while `unseen`: Save waits
    /// until every row of the block was inside one of them.
    views: Vec<(f32, f32)>,
    /// What the user must know of the last paste before Save (more keys, headers not kept, a
    /// key in the path), repeated in the footer: the Address lines can be scrolled away.
    notices: Vec<&'static str>,
    sent: Sent,
    /// The "Let agents in this folder use it" box as the user left it (it counts only while the
    /// folder's switch can be used).
    folder: bool,
    reads: bool,
    focus: Option<Field>,
    /// Escape left the field: the form still takes the next key (a second Escape cancels).
    armed: bool,
    /// What the form says about the last move of a key, under the Key box.
    line: Option<String>,
    /// A refusal of the last Save (the service's fixed sentence), by the buttons.
    failure: Option<String>,
    /// `QuickAdd` was sent and has not answered.
    saving: bool,
    pub hover: Option<FHit>,
    pub width: f32,
    scroll: f32,
    scrolled_for: Option<Field>,
    painted: u64,
    rects: Vec<(Field, Rect)>,
    body: Rect,
    area_h: f32,
    content_h: f32,
}

impl QuickForm {
    pub fn new() -> QuickForm {
        let mut f = QuickForm {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name: TextInput::new().with_placeholder("stage-azure"),
            address: TextInput::new().with_placeholder(ADDRESS_PLACEHOLDER),
            extra: TextInput::new(),
            key: SecretInput::new(),
            notes: TextInput::new().with_placeholder("Optional: what the agent should know about this API"),
            headers: Vec::new(),
            test: None,
            pasted: None,
            example: None,
            address_line: None,
            latch: None,
            pasted_base: None,
            proposed: None,
            host_cut: None,
            unseen: false,
            scroll_to_block: false,
            views: Vec::new(),
            notices: Vec::new(),
            sent: Sent::Bearer,
            folder: true,
            reads: READS_DEFAULT,
            focus: None,
            armed: false,
            line: None,
            failure: None,
            saving: false,
            hover: None,
            width: 0.0,
            scroll: 0.0,
            scrolled_for: None,
            painted: 0,
            rects: Vec::new(),
            body: Rect::ZERO,
            area_h: 0.0,
            content_h: 0.0,
        };
        f.key.placeholder = "Paste or type the key".into();
        f.set_focus(Some(Field::Name));
        f
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// A new form filled from a checked proposal: the plain boxes, "Sent as", the fixed headers
    /// (each with Remove) and the example as the Notes box's first line. The Key box stays empty;
    /// no test request; the focus on the Address box (the first thing to check).
    fn from_proposal(p: &propose::Checked, agent: Proposer, row: u64) -> QuickForm {
        let mut q = QuickForm::new();
        q.name.set_text(p.name());
        q.address.set_text(p.base_url());
        let (sent, second) = match p.auth() {
            Auth::Basic { username_is_secret: true, .. } => (Sent::BasicUser, ""),
            Auth::Basic { .. } => (Sent::Basic, p.user_name().unwrap_or("")),
            Auth::Header { header, .. } => (Sent::Header, header.as_str()),
            Auth::Query { param, .. } => (Sent::Query, param.as_str()),
            Auth::Bearer { .. } | Auth::None => (Sent::Bearer, ""),
        };
        q.sent = sent;
        q.extra.set_text(second);
        q.extra.placeholder = if sent == Sent::Basic { "user".into() } else { String::new() };
        q.pasted = Some(p.auth().clone());
        q.headers = p.fixed_headers().to_vec();
        if let Some(ex) = p.example().and_then(example_line) {
            q.notes.set_text(ex.as_str());
            q.notes.set_selection(0, 0);
            q.example = Some(ex);
        }
        q.test = None;
        let filled = (q.name.text().to_string(), q.address.text().to_string(), q.extra.text().to_string());
        q.proposed = Some(ProposedForm { agent, on: ferrum_vault::today_utc(), row, host: p.host().to_ascii_lowercase(), filled });
        // reads ask (a second guard: the switch is not shown, and `template` writes ask too)
        q.reads = false;
        q.unseen = true;
        q.set_focus(Some(Field::Address));
        q
    }

    /// A proposed form the user has not touched: its plain boxes as filled (the notes its
    /// example line or empty) and the Key box empty.
    fn untouched(&self) -> bool {
        let Some(p) = &self.proposed else { return false };
        let notes = self.notes.text();
        let notes_as_filled = self.example.as_deref().map_or(notes.is_empty(), |ex| ex == notes);
        (self.name.text(), self.address.text(), self.extra.text()) == (p.filled.0.as_str(), p.filled.1.as_str(), p.filled.2.as_str()) && notes_as_filled && self.key.is_empty()
    }

    /// The word the key is sent after (a header's prefix), while "Sent as" and the second box
    /// still say the header it came with: what Save writes.
    fn prefix_word(&self) -> Option<&str> {
        match (&self.pasted, self.sent) {
            (Some(Auth::Header { header, prefix: Some(p), .. }), Sent::Header) if header == self.extra.text().trim() && !p.trim().is_empty() => Some(p.trim()),
            _ => None,
        }
    }

    /// A proposed form whose address left the proposal's host: the proposal's headers go (they
    /// belonged to that host), and the line says so.
    fn check_proposed_host(&mut self) {
        let Some(p) = &self.proposed else { return };
        if self.headers.is_empty() {
            return;
        }
        let host = parse_base(self.address.text().trim(), false).ok().map(|b| b.host().to_ascii_lowercase());
        if host.as_deref() != Some(p.host.as_str()) {
            self.headers.clear();
            self.views.clear();
            self.address_line = Some((PROPOSED_DROPPED.to_string(), false));
        }
    }

    /// Save tests first: a pasted `GET` gave a test request, and the form is no proposed one.
    fn tests_first(&self) -> bool {
        self.test.is_some() && self.proposed.is_none()
    }

    /// Something was typed (closing then loses it).
    pub fn changed(&self) -> bool {
        !self.name.text().is_empty() || !self.address.text().is_empty() || !self.extra.text().is_empty() || !self.key.is_empty() || !self.notes.text().is_empty() || !self.headers.is_empty()
    }

    /// The name as it will be saved ([`model::quick_name`] of what was typed).
    pub fn final_name(&self) -> String {
        model::quick_name(self.name.text().trim())
    }

    fn input_mut(&mut self, f: Field) -> Option<&mut TextInput> {
        match f {
            Field::Name => Some(&mut self.name),
            Field::Address => Some(&mut self.address),
            Field::Extra => Some(&mut self.extra),
            Field::Notes => Some(&mut self.notes),
            _ => None,
        }
    }

    fn input(&self, f: Field) -> Option<&TextInput> {
        match f {
            Field::Name => Some(&self.name),
            Field::Address => Some(&self.address),
            Field::Extra => Some(&self.extra),
            Field::Notes => Some(&self.notes),
            _ => None,
        }
    }

    /// The controls' own focus follows `focus` (and `live`: the view has the keyboard).
    fn sync_controls(&mut self, live: bool) {
        let on = |f: Field, me: Option<Field>| live && me == Some(f);
        let focus = self.focus;
        self.name.set_focused(on(Field::Name, focus));
        self.address.set_focused(on(Field::Address, focus));
        self.extra.set_focused(on(Field::Extra, focus));
        self.notes.set_focused(on(Field::Notes, focus));
        self.key.set_focused(on(Field::Key, focus));
    }

    /// The stops of Tab for a window whose folder switch can (`folder`) or cannot be used.
    fn stops(&self, folder: bool) -> Vec<Field> {
        let mut v = vec![Field::Name, Field::Address, Field::Key, Field::Sent];
        if self.sent.extra_label().is_some() {
            v.push(Field::Extra);
        }
        v.push(Field::Notes);
        v.extend((0..self.headers.len()).filter_map(|i| u8::try_from(i).ok()).map(Field::Remove));
        if folder {
            v.push(Field::Folder);
        }
        // a proposed form has no reads switch: no stop for it
        if self.proposed.is_none() {
            v.push(Field::Reads);
        }
        v.extend([Field::Save, Field::Advanced, Field::Cancel]);
        v
    }

    /// Move the focus to `f`. A plain box that is left is judged first (a key typed there goes
    /// to the Key box).
    fn set_focus(&mut self, f: Option<Field>) {
        if let Some(old) = self.focus.filter(|o| Some(*o) != f) {
            self.judge(old);
            self.latch = None;
        }
        self.focus = f;
        self.armed = false;
        self.sync_controls(true);
    }

    fn walk(&mut self, folder: bool, d: i64) {
        let stops = self.stops(folder);
        let n = stops.len() as i64;
        let cur = self.focus.and_then(|c| stops.iter().position(|s| *s == c));
        let next = match cur {
            Some(i) => (i as i64 + d).rem_euclid(n),
            None if d > 0 => 0,
            None => n - 1,
        };
        self.set_focus(Some(stops[next as usize]));
    }

    // ---------------------------------------------------------------- a key in the wrong box

    /// Does the plain box `f` hold text that looks like a key (a pasted command line counts as
    /// one in the address box: it may hold a key)?
    fn flagged(&self, f: Field) -> bool {
        let Some(t) = self.input(f).map(|i| i.text().trim()) else { return false };
        // every word on its own too (a key typed inside a sentence)
        if matches!(f, Field::Name | Field::Extra) && key_word(t).is_some() {
            return true;
        }
        match f {
            Field::Name => model::looks_like_a_key(t, 32, model::env_name_byte),
            Field::Address => is_address_key(t),
            Field::Extra => match self.sent {
                Sent::Basic => model::looks_like_key(t),
                Sent::Header => model::looks_like_a_key(t, 64, model::header_name_byte),
                Sent::Query => model::looks_like_a_key(t, 64, model::query_param_byte),
                Sent::Bearer | Sent::BasicUser => false,
            },
            Field::Notes => notes_hold_a_key(t),
            _ => false,
        }
    }

    /// Judge the plain box `f`: text that looks like a key (a key-shaped word, in Name and the
    /// second box) is moved to the Key box, or dropped when the Key box already holds one; the
    /// Notes box is wiped. The box is wiped (zeroized, undo history too). Some(true): moved to
    /// the Key box; Some(false): dropped; None: nothing found.
    fn judge(&mut self, f: Field) -> Option<bool> {
        if !self.flagged(f) {
            return None;
        }
        let t = self.input(f).map(|i| i.text().trim())?;
        // the key: the key-shaped word, else the whole text
        let moved = Zeroizing::new(key_word(t).unwrap_or(t).to_string());
        if let Some(i) = self.input_mut(f) {
            i.wipe();
        }
        if f == Field::Notes {
            // notes are free text: nothing of them goes to the Key box
            self.line = Some(NOTES_KEY.to_string());
            self.example = None;
            return Some(false);
        }
        if self.key.is_empty() {
            self.key.paste(&moved);
            self.line = Some(KEY_MOVED.to_string());
            Some(true)
        } else {
            self.line = Some(KEY_REMOVED.to_string());
            Some(false)
        }
    }

    /// After an edit of the plain box `f` (`typed`: text from a text event of any length, not
    /// the clipboard), in the event that made it. The Address box never holds white space or
    /// a curl word: it is wiped and latched with nothing to divert. Every box is judged at once
    /// (a key typed inside a sentence goes in that event); a key found in typed text latches
    /// the box, so the rest of the key never lands in it. Typed text never starts a command
    /// read (only a one-event paste does).
    fn after_edit(&mut self, f: Field, typed: bool) {
        self.failure = None;
        if f == Field::Address {
            // (the line that pasted parts were dropped stays while the address is edited)
            if self.address_line.as_ref().is_some_and(|(t, _)| t != PASTED_DROPPED && t != PROPOSED_DROPPED) {
                self.address_line = None;
            }
            self.check_origin();
            self.check_proposed_host();
            let t = self.address.text();
            if t.trim().contains(char::is_whitespace) || curl::looks_like_curl(t) {
                self.address.wipe();
                self.latch = Some(Latch { field: f, to_key: false, ended: true });
                self.address_line = Some((ADDRESS_LATCHED.to_string(), true));
                return;
            }
        }
        if let Some(to_key) = self.judge(f)
            && typed
        {
            self.latch = Some(Latch { field: f, to_key, ended: false });
        }
    }

    /// The Address box no longer holds the pasted command's origin, or holds a path: the pasted
    /// headers and test request belonged to that origin and are dropped (the notes stay: they
    /// are in view and editable).
    fn check_origin(&mut self) {
        let Some(base) = self.pasted_base.as_deref() else { return };
        if self.headers.is_empty() && self.test.is_none() {
            return;
        }
        let t = self.address.text().trim().to_ascii_lowercase();
        let (origin, path) = split_origin(&t);
        if origin != base || !matches!(path, "" | "/") {
            self.headers.clear();
            self.test = None;
            self.pasted_base = None;
            self.unseen = false;
            self.address_line = Some((PASTED_DROPPED.to_string(), false));
        }
    }

    // ---------------------------------------------------------------- a pasted command

    /// Read a pasted command that arrived in the plain box `from` (`text`: the box's text with
    /// the paste in it, line breaks kept). Called in the event that brought it, before any
    /// paint. The box it arrived in and the Address box are wiped first, whatever comes of it;
    /// what the last paste put in the form goes too. Nothing of `text` is said or dumped: the
    /// lines are fixed sentences.
    fn read_paste(&mut self, from: Field, text: &str) {
        if let Some(i) = self.input_mut(from) {
            i.wipe();
        }
        self.address.wipe();
        self.clear_pasted();
        self.line = None;
        self.failure = None;
        match curl::parse(text) {
            Err(e) => self.address_line = Some((e.sentence().to_string(), true)),
            Ok(p) => self.take(p),
        }
    }

    /// What the last paste put in the form, taken out (the notes only while they are still its
    /// example line).
    fn clear_pasted(&mut self) {
        if self.example.take().is_some_and(|ex| ex == self.notes.text()) {
            self.notes.wipe();
        }
        self.headers.clear();
        self.test = None;
        self.pasted = None;
        self.address_line = None;
        self.pasted_base = None;
        self.unseen = false;
        self.scroll_to_block = false;
        self.views.clear();
        self.notices.clear();
        self.latch = None;
    }

    /// The parts of a read command, moved into the form; `p` is dropped (its key wiped) here.
    fn take(&mut self, p: curl::Parsed) {
        // a key this form cannot keep: refused, nothing kept
        if matches!(p.auth, Auth::None) && p.more_keys {
            self.address_line = Some((NO_STORABLE_KEY.to_string(), true));
            return;
        }
        // a key-like user name with a password: two keys, one Key box
        let lone_user = matches!(p.auth, Auth::Basic { username_is_secret: true, .. }) && !p.secrets.iter().any(|(f, _)| f == "password");
        if matches!(p.auth, Auth::Basic { username_is_secret: true, .. }) && !lone_user {
            self.address_line = Some((USER_NAME_KEY.to_string(), true));
            return;
        }
        self.address.set_text(p.base_url.as_str());
        self.pasted_base = Some(p.base_url.to_ascii_lowercase());
        let mut said: Vec<&str> = Vec::new();
        // the key: the password of Basic, else the one secret
        let key = p.secrets.iter().find(|(f, _)| f == "password").or_else(|| p.secrets.first());
        match key {
            None => said.push(NO_KEY_READ),
            Some((_, v)) => {
                said.push(READ_FROM_CURL);
                if self.key.is_empty() {
                    self.key.paste(v.expose());
                } else {
                    said.push(KEY_KEPT);
                }
            }
        }
        let (sent, second) = match &p.auth {
            Auth::Bearer { .. } => (Some(Sent::Bearer), String::new()),
            // the key as the user name: it went to the Key box above, the second box stays empty
            Auth::Basic { .. } if lone_user => (Some(Sent::BasicUser), String::new()),
            Auth::Basic { .. } => (Some(Sent::Basic), p.plain.get("username").cloned().unwrap_or_default()),
            Auth::Header { header, .. } => (Some(Sent::Header), header.clone()),
            Auth::Query { param, .. } => (Some(Sent::Query), param.clone()),
            Auth::None => (None, String::new()),
        };
        if let Some(s) = sent {
            self.sent = s;
            self.extra.wipe();
            self.extra.set_text(second);
            self.extra.placeholder = if s == Sent::Basic { "user".into() } else { String::new() };
            self.pasted = Some(p.auth.clone());
        }
        self.headers = p.fixed_headers.clone();
        if p.path_key {
            said.push(PATH_KEY);
            self.notices.push(PATH_KEY);
        } else {
            self.test = p.test.clone();
            if let Some(ex) = p.example.as_deref().and_then(example_line)
                && self.notes.text().trim().is_empty()
            {
                self.notes.set_text(ex.as_str());
                // the line's start in view ("Example: GET /…"), not its end
                self.notes.set_selection(0, 0);
                self.example = Some(ex);
            }
        }
        if p.more_keys {
            said.push(MORE_KEYS);
            self.notices.push(MORE_KEYS);
        }
        if p.dropped_headers {
            said.push(DROPPED_HEADERS);
            self.notices.push(DROPPED_HEADERS);
        }
        self.address_line = Some((said.join(" "), false));
        // what agents can see is brought into view, and Save waits until it was
        self.unseen = self.example.is_some() || !self.headers.is_empty();
        self.scroll_to_block = self.unseen;
    }

    /// Remove the kept fixed header `i` (it is not saved); the focus stays among the buttons.
    fn remove_header(&mut self, i: u8) {
        let i = usize::from(i);
        if i < self.headers.len() {
            self.headers.remove(i);
        }
        // the rows below it moved: what was shown is judged again
        self.views.clear();
        let next = if self.headers.is_empty() { Field::Notes } else { Field::Remove(u8::try_from(i.min(self.headers.len() - 1)).unwrap_or(0)) };
        if matches!(self.focus, Some(Field::Remove(_))) {
            self.focus = Some(next);
        }
    }

    /// Every plain box wiped (the form closes).
    fn wipe_all(&mut self) {
        for i in [&mut self.name, &mut self.address, &mut self.extra, &mut self.notes] {
            i.wipe();
        }
        self.key.wipe();
    }

    // ---------------------------------------------------------------- what is wrong

    /// The refusal of box `f` for the text it holds now (none for an empty box: that is what
    /// [`QuickForm::problem`] says). Fixed sentences: nothing typed is repeated.
    fn field_error(&self, f: Field, snap: Option<&Snapshot>) -> Option<String> {
        match f {
            Field::Name => {
                let typed = self.name.text().trim();
                if typed.is_empty() {
                    return None;
                }
                let name = self.final_name();
                if let Err(e) = model::check_quick_name(&name) {
                    return Some(sentence(&e));
                }
                snap.filter(|s| s.connections.template(&name).is_some()).map(|_| ferrum_vault::service::QUICK_EXISTS.replace("{name}", &name))
            }
            Field::Address => {
                let a = self.address.text().trim();
                (!a.is_empty()).then(|| model::check_quick_address(a, false).err()).flatten().map(|e| sentence(&e))
            }
            Field::Extra => {
                let t = self.extra.text().trim();
                if t.is_empty() {
                    return None;
                }
                match self.sent {
                    Sent::Bearer | Sent::BasicUser => None,
                    Sent::Basic => model::check_quick_user(t).err(),
                    Sent::Header => model::check_header_name(t).err().map(|e| sentence(&e.0)),
                    Sent::Query => (!t.bytes().all(model::query_param_byte) || t.len() > 64).then(|| "This parameter name is not valid: A-Z, a-z, 0-9, . _ -, at most 64.".to_string()),
                }
            }
            _ => None,
        }
    }

    /// The first thing that keeps Save from working: its field and a sentence.
    pub fn problem(&self, snap: Option<&Snapshot>) -> Option<(Field, String)> {
        if snap.is_none() {
            return Some((Field::Name, forms::LOADING.to_string()));
        }
        if self.name.text().trim().is_empty() {
            return Some((Field::Name, "Type a name.".into()));
        }
        if let Some(e) = self.field_error(Field::Name, snap) {
            return Some((Field::Name, e));
        }
        if self.address.text().trim().is_empty() {
            return Some((Field::Address, "Type the address.".into()));
        }
        if let Some(e) = self.field_error(Field::Address, snap) {
            return Some((Field::Address, e));
        }
        if self.key.is_empty() {
            return Some((Field::Key, "Type the key.".into()));
        }
        if let Some(label) = self.sent.extra_label() {
            if self.extra.text().trim().is_empty() {
                return Some((Field::Extra, format!("Type the {}.", label.to_lowercase())));
            }
            if let Some(e) = self.field_error(Field::Extra, snap) {
                return Some((Field::Extra, e));
            }
        }
        if notes_suspicious(self.notes.text()) {
            return Some((Field::Notes, NOTES_SUSPICIOUS.to_string()));
        }
        if self.unseen {
            return Some((Field::Notes, SCROLL_FIRST.to_string()));
        }
        None
    }

    /// The footer's line: what agents can see of this connection.
    fn agents_see(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if !self.address.text().trim().is_empty() {
            parts.push("the address".into());
        }
        if self.sent == Sent::Basic && !self.extra.text().trim().is_empty() {
            parts.push("the user name".into());
        }
        if !self.notes.text().trim().is_empty() {
            parts.push("the notes".into());
        }
        match self.headers.len() {
            0 => {}
            1 => parts.push("1 header".into()),
            n => parts.push(format!("{n} headers")),
        }
        if self.tests_first() {
            parts.push("the test request".into());
        }
        (!parts.is_empty()).then(|| format!("Agents can see: {}.", parts.join(", ")))
    }

    /// "Sent as" changed: the second box starts from the scheme's default.
    fn set_sent(&mut self, s: Sent) {
        if self.sent == s {
            return;
        }
        self.sent = s;
        self.pasted = None;
        let t = match s {
            Sent::Header => HEADER_DEFAULT,
            Sent::Query => PARAM_DEFAULT,
            _ => "",
        };
        self.extra.wipe();
        self.extra.set_text(t);
        self.extra.placeholder = match s {
            Sent::Basic => "user".into(),
            _ => String::new(),
        };
        if s.extra_label().is_none() && self.focus == Some(Field::Extra) {
            self.set_focus(Some(Field::Sent));
        }
        self.failure = None;
    }

    /// The template, its secret field's name, the plain values and the key to send.
    /// How the key is sent: as the paste read it (a header's prefix word) while "Sent as" and
    /// the second box still say so, else as they say.
    fn auth(&self, extra: &str) -> Auth {
        match (&self.pasted, self.sent) {
            (Some(a @ Auth::Header { header, .. }), Sent::Header) if header == extra => return a.clone(),
            (Some(a @ Auth::Query { param, .. }), Sent::Query) if param == extra => return a.clone(),
            _ => {}
        }
        match self.sent {
            Sent::Bearer => Auth::Bearer { token: "token".into() },
            Sent::Basic => Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: false },
            // an empty password field name: no password, the user name is the one key
            Sent::BasicUser => Auth::Basic { username: "username".into(), password: String::new(), username_is_secret: true },
            Sent::Header => Auth::Header { header: extra.to_string(), prefix: None, value: "value".into() },
            Sent::Query => Auth::Query { param: extra.to_string(), value: "value".into() },
        }
    }

    /// The pasted parts in view (fixed headers, notes, test request) set on a template.
    fn add_pasted(&self, t: &mut model::Template) {
        t.fixed_headers = self.headers.iter().cloned().collect();
        t.notes = self.notes.text().trim().to_string();
        t.test = self.test.as_ref().map(|(method, path)| TestRequest { method: method.clone(), path: path.clone(), expect: "200-299".into() });
    }

    fn template(&mut self, reads: bool) -> Result<Built, String> {
        let extra = self.extra.text().trim().to_string();
        let auth = self.auth(&extra);
        // a proposed key always asks before reads: its first request shows a card
        let reads = reads && self.proposed.is_none();
        let mut t = model::quick_template(&self.final_name(), self.address.text().trim(), auth, reads)?;
        self.add_pasted(&mut t);
        if let Some(p) = &self.proposed {
            t.proposed = Some(Proposed { agent: p.agent, on: p.on.clone(), used: false });
            // no test request: it would send the new key at once, without a card
            t.test = None;
        }
        t.validate().map_err(|e| e.0)?;
        let mut plain = BTreeMap::new();
        if self.sent == Sent::Basic {
            plain.insert("username".to_string(), extra);
        }
        let field = t.secret_fields().first().map(|f| f.to_string()).ok_or_else(|| "This connection has no key to type.".to_string())?;
        // moved out and put back: the box keeps its key while the save is in flight (a refusal
        // leaves it there to try again), the command owns the copy that is sent
        let v = self.key.take();
        self.key.paste(v.expose());
        Ok((t, vec![(field, v)], plain))
    }
}

impl Default for QuickForm {
    fn default() -> Self {
        QuickForm::new()
    }
}

/// A latched plain box: it stores no text until its focus leaves or Backspace is pressed in it.
/// Typed text up to the first white space goes to the Key box (`to_key`: the key found there
/// went to it, so the key is saved whole) or nowhere; from the first white space on
/// (`ended`) nothing goes anywhere.
#[derive(Clone, Copy, Debug)]
struct Latch {
    field: Field,
    to_key: bool,
    ended: bool,
}

impl Latch {
    /// Text typed into the latched box: its part before the first white space, when that part
    /// still goes to the Key box (the rest is dropped).
    fn take<'a>(&mut self, text: &'a str) -> Option<&'a str> {
        if self.ended {
            return None;
        }
        let head = match text.find(char::is_whitespace) {
            Some(i) => {
                self.ended = true;
                text.get(..i).unwrap_or("")
            }
            None => text,
        };
        (self.to_key && !head.is_empty()).then_some(head)
    }
}

/// What a save sends: the template, the key by its field's name, the plain values.
type Built = (model::Template, Vec<(String, SecretValue)>, BTreeMap<String, String>);

/// The address box holds text that is not a base address but looks like a key.
fn is_address_key(t: &str) -> bool {
    let lower = t.get(..8).unwrap_or(t).to_ascii_lowercase();
    !lower.starts_with("https://") && !lower.starts_with("http://") && !curl::looks_like_curl(t) && model::looks_like_a_key(t, 2048, |b| b.is_ascii_graphic())
}

/// The first white-space-separated word with a key's shape ([`model::looks_like_key`]).
fn key_word(t: &str) -> Option<&str> {
    t.split_whitespace().find(|w| model::looks_like_key(w))
}

/// Notes with a piece the parser's piece rule would keep secret (`?` splits too: the example
/// line joins a path and its first query name there).
fn notes_suspicious(t: &str) -> bool {
    t.split('?').any(curl::pieces_suspicious)
}

/// `scheme://authority` and the rest of an address (lower case given).
fn split_origin(t: &str) -> (&str, &str) {
    let after = t.find("://").map_or(0, |i| i + 3);
    let end = t.get(after..).and_then(|r| r.find(['/', '?', '#'])).map_or(t.len(), |i| after + i);
    (t.get(..end).unwrap_or(t), t.get(end..).unwrap_or(""))
}

/// The Notes box holds a piece with a key's shape (cut at white space and `/ ? & = ; , : @`).
fn notes_hold_a_key(t: &str) -> bool {
    t.split(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '&' | '=' | ';' | ',' | ':' | '@')).any(model::looks_like_key)
}

/// The Notes box's example line for a pasted command's example: "Example: GET /…", cut after
/// a `&` or `/` with an ellipsis when longer than [`EXAMPLE_MAX`] characters (none when it
/// cannot be cut there).
fn example_line(ex: &str) -> Option<String> {
    let full = format!("Example: {ex}");
    if full.chars().count() <= EXAMPLE_MAX {
        return Some(full);
    }
    let head = "Example: ".len() + ex.find(' ').map_or(0, |i| i + 1);
    let cut = full.char_indices().take(EXAMPLE_MAX).filter(|(i, c)| *i > head && matches!(c, '&' | '/')).last()?.0;
    Some(format!("{}\u{2026}", full.get(..=cut)?))
}

/// A model sentence with its first letter capitalised and a full stop.
fn sentence(m: &str) -> String {
    let mut c = m.chars();
    let mut s: String = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
    if !s.ends_with(['.', '?', '!']) {
        s.push('.');
    }
    s
}

// -------------------------------------------------------------------- the window's facts

/// What the form needs from the window.
struct Facts {
    /// The folder's switch can be used here, and why not.
    switch: super::actions::SwitchState,
    folder: Option<String>,
}

fn facts(wb: &Workbench) -> Facts {
    Facts { switch: super::actions::switch_state(wb), folder: super::folder_key(wb) }
}

impl Facts {
    fn folder_usable(&self) -> bool {
        self.switch == super::actions::SwitchState::Enabled
    }
}

// -------------------------------------------------------------------- the address block

/// The address block of a proposed form, from the Address box's text as the base URL rule reads it: the
/// host whole, the "over https" line (and whether a port is named), or the rule's sentence; and
/// the host facts of the user's own keys (none while there is no snapshot).
struct Block {
    host: Option<String>,
    over: Option<(String, bool)>,
    error: Option<String>,
    facts: Vec<(String, bool)>,
}

fn block_of(q: &QuickForm, snap: Option<&Snapshot>) -> Block {
    let a = q.address.text().trim();
    let refused = |e: String| Block { host: None, over: None, error: Some(e), facts: Vec::new() };
    if a.is_empty() {
        return refused("Type the address.".into());
    }
    if let Err(e) = model::check_quick_address(a, false) {
        return refused(sentence(&e));
    }
    let base = match parse_base(a, false) {
        Ok(b) => b,
        Err(e) => return refused(sentence(e.reason())),
    };
    let host = base.host().to_string();
    let mut over = String::from("over https");
    if let Some(port) = base.port() {
        over.push_str(&format!(", port {port}"));
    }
    if !base.prefix().is_empty() {
        over.push_str(&format!(", under {}", base.prefix()));
    }
    let facts = snap.map(|s| host_facts(&host, &q.final_name(), s)).unwrap_or_default();
    Block { host: Some(host), over: Some((over, base.port().is_some())), error: None, facts }
}

/// The host facts, each a fixed sentence and whether it warns: the shared
/// ending; then one of the same host, a look-alike, the same ending, or none (within a kind the
/// first key in name order); and a name close to a key's whose host is another. From the user's
/// own keys, for the form's paint and dump only.
fn host_facts(host: &str, name: &str, snap: &Snapshot) -> Vec<(String, bool)> {
    let mut keys: Vec<(&str, String)> = snap.connections.templates.iter().filter_map(|t| parse_base(&t.base_url, true).ok().map(|b| (t.name.as_str(), b.host().to_string()))).collect();
    keys.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = Vec::new();
    if let Some(suffix) = propose::shared_suffix(host) {
        out.push((SHARED_HOST.replace("{suffix}", suffix), true));
    }
    let say = |t: &str, n: &str, h: &str| t.replace("{name}", n).replace("{host}", h);
    if let Some((n, h)) = keys.iter().find(|(_, h)| h == host) {
        out.push((say(KNOWN_HOST, n, h), false));
    } else if let Some((n, h)) = keys.iter().find(|(_, h)| propose::close_host(host, h)) {
        out.push((say(CLOSE_HOST, n, h), true));
    } else if let Some((n, h)) = keys.iter().find(|(_, h)| propose::same_ending(host, h)) {
        out.push((say(SAME_ENDING, n, h), false));
    } else {
        out.push((NEW_HOST.to_string(), false));
    }
    if let Some((n, h)) = keys.iter().find(|(n, h)| h != host && propose::close_name(name, n)) {
        out.push((say(CLOSE_NAME, n, h), false));
    }
    out
}

/// The host cut into rows of `n` characters (by character, never elided): the estimate used
/// before a paint measured it.
fn host_rows(host: &str, n: usize) -> Vec<String> {
    let chars: Vec<char> = host.chars().collect();
    chars.chunks(n.max(1)).map(|c| c.iter().collect()).collect()
}

/// The room of a host row in a form `width` wide.
fn host_room(m: &Metrics, width: f32) -> f32 {
    let w = (width - m.px(8.0) * 2.0).max(m.px(80.0));
    (w - m.px(12.0)).max(1.0)
}

/// The host cut into rows by the measured width of the font it is painted in, so no row is
/// wider than `room` (a row holds at least one character).
pub(crate) fn measured_host_rows(cx: &mut Cx, host: &str, size: f32, room: f32) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    for c in host.chars() {
        let mut next = row.clone();
        next.push(c);
        if !row.is_empty() && cx.text().shape(&next, FontId::MONO, size, ferrum_gfx::Color::WHITE).width() > room {
            rows.push(std::mem::take(&mut row));
            row.push(c);
        } else {
            row = next;
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// The banner's first line: the agent's kind, never a chat's title.
fn proposed_by(agent: Proposer) -> String {
    agent.label().map_or_else(|| PROPOSED_BY_UNKNOWN.to_string(), |a| PROPOSED_BY.replace("{agent}", a))
}

// -------------------------------------------------------------------- layout

#[derive(Clone, Debug)]
enum Piece {
    Title(String),
    Label(String),
    Hint(String),
    Error(String),
    Input(Field),
    /// A kept fixed header: "name: value".
    Header(String),
    /// A row of the host of a proposed form (monospace, never elided).
    Host(String),
    /// A line in the warning colour (a host fact).
    Warn(String),
    /// "Reads ask first" in place of the switch (no hit).
    ReadsAsk,
    Pick,
    Check,
    Switch,
    Button(Field),
}

#[derive(Clone, Debug)]
struct Placed {
    rect: Rect,
    piece: Piece,
    hit: Option<(Rect, FHit)>,
    footer: bool,
}

struct Lay<'a> {
    m: &'a Metrics,
    out: Vec<Placed>,
    y: f32,
    x0: f32,
    w: f32,
    chars: usize,
    footer: bool,
    /// The top and bottom (body coordinates) of what agents can see: the notes, the headers, the
    /// test request.
    block: (f32, f32),
}

impl Lay<'_> {
    fn put(&mut self, rect: Rect, piece: Piece, hit: Option<(Rect, FHit)>) {
        self.out.push(Placed { rect, piece, hit, footer: self.footer });
    }

    fn lines(&mut self, text: &str, error: bool) {
        let line_h = self.m.px(16.0);
        for l in super::form_view::wrap(text, self.chars) {
            let r = Rect::new(self.x0, self.y, self.w, line_h);
            self.put(r, if error { Piece::Error(l) } else { Piece::Hint(l) }, None);
            self.y += line_h;
        }
    }
}

/// The form's pieces, the height of its body (it scrolls) and of its footer (it does not).
fn layout(q: &QuickForm, f: &Facts, snap: Option<&Snapshot>, m: &Metrics, width: f32) -> (Vec<Placed>, f32, f32, (f32, f32)) {
    let pad = m.px(8.0);
    let gap = m.px(6.0);
    let (lh, label_h, line_h) = (m.px(24.0), m.px(18.0), m.px(22.0));
    let w = (width - pad * 2.0).max(m.px(80.0));
    let chars = ((w / (m.ui_small * 0.55)).max(10.0)) as usize;
    let mut l = Lay { m, out: Vec::new(), y: 0.0, x0: pad, w, chars, footer: false, block: (0.0, 0.0) };
    l.put(Rect::new(0.0, 0.0, width, m.px(22.0)), Piece::Title("Add key".into()), None);
    l.y = m.px(22.0) + gap;
    // a proposed form: the banner (the agent's kind, never a chat's title)
    if let Some(p) = &q.proposed {
        l.put(Rect::new(pad, l.y, w, label_h), Piece::Header(proposed_by(p.agent)), None);
        l.y += label_h;
        l.lines(PROPOSED_HINT, false);
        l.y += gap;
    }
    // a labelled box, its refusal or hint under it
    let boxed = |l: &mut Lay, field: Field, label: &str, hint: Option<String>, error: Option<String>| {
        l.put(Rect::new(pad, l.y, w, label_h), Piece::Label(label.into()), None);
        l.y += label_h;
        let r = Rect::new(pad, l.y, w, lh);
        l.put(r, Piece::Input(field), Some((Rect::new(pad, l.y - label_h, w, lh + label_h), field.hit())));
        l.y += lh;
        match (error, hint) {
            (Some(e), _) => l.lines(&e, true),
            (None, Some(h)) => l.lines(&h, false),
            _ => {}
        }
        l.y += gap;
    };
    // Name: what it will be saved as, and how to say it in a chat
    let typed = q.name.text().trim().to_string();
    let name_error = q.field_error(Field::Name, snap);
    let name_hint = if typed.is_empty() {
        Some(NAME_HINT.to_string())
    } else if name_error.is_none() {
        let n = q.final_name();
        Some(if n != typed { format!("Will be saved as {n}. In chat: use {n} to \u{2026}") } else { format!("In chat: use {n} to \u{2026}") })
    } else {
        None
    };
    let taken = q.proposed.is_some() && name_error.is_some() && snap.is_some_and(|s| s.connections.template(&q.final_name()).is_some());
    boxed(&mut l, Field::Name, "Name", name_hint, name_error);
    if taken {
        l.y -= gap;
        l.lines(NAME_TAKEN_HINT, false);
        l.y += gap;
    }
    let (address_hint, address_error) = match &q.address_line {
        Some((t, true)) => (None, Some(t.clone())),
        Some((t, false)) => (Some(t.clone()), q.field_error(Field::Address, snap)),
        // a proposed form: the address block under the box says it
        None if q.proposed.is_some() => (None, None),
        None => (Some(ADDRESS_HINT.to_string()), q.field_error(Field::Address, snap)),
    };
    boxed(&mut l, Field::Address, "Address or curl command", address_hint, address_error);
    // a proposed form: the address block, then everything to "Agents can see these" is the
    // one range Save waits for
    let mut block_top = None;
    if q.proposed.is_some() {
        block_top = Some(l.y);
        let b = block_of(q, snap);
        l.put(Rect::new(pad, l.y, w, label_h), Piece::Label(SENT_TO.into()), None);
        l.y += label_h;
        if let Some(host) = &b.host {
            // monospace, by character: a cell is at most 0.65 of the size (no shaping here)
            let indent = m.px(12.0);
            // the rows the last paint cut by measured width; before one, an estimate
            let room = host_room(m, width);
            let rows = match &q.host_cut {
                Some((h, r, rows)) if h == host && (*r - room).abs() < 0.5 => rows.clone(),
                _ => host_rows(host, ((room / (m.ui_small * 0.65)).floor() as usize).max(8)),
            };
            for t in rows {
                l.put(Rect::new(pad + indent, l.y, w - indent, label_h), Piece::Host(t), None);
                l.y += label_h;
            }
        }
        if let Some((over, port)) = &b.over {
            for t in super::form_view::wrap(over, chars) {
                let r = Rect::new(pad + m.px(12.0), l.y, w - m.px(12.0), m.px(16.0));
                l.put(r, if *port { Piece::Warn(t) } else { Piece::Hint(t) }, None);
                l.y += m.px(16.0);
            }
        }
        if let Some(e) = &b.error {
            l.lines(e, true);
        } else {
            l.lines(HOST_HINT, false);
        }
        for (t, warn) in &b.facts {
            for t in super::form_view::wrap(t, chars) {
                let r = Rect::new(pad, l.y, w, m.px(16.0));
                l.put(r, if *warn { Piece::Warn(t) } else { Piece::Hint(t) }, None);
                l.y += m.px(16.0);
            }
        }
        l.y += gap;
    }
    // Key: the line of a moved key is under it
    l.put(Rect::new(pad, l.y, w, label_h), Piece::Label("Key".into()), None);
    l.y += label_h;
    let kr = Rect::new(pad, l.y, w, lh);
    l.put(kr, Piece::Input(Field::Key), Some((Rect::new(pad, l.y - label_h, w, lh + label_h), Field::Key.hit())));
    l.y += lh;
    match &q.line {
        Some(t) => l.lines(t, false),
        None => l.lines(KEY_HINT, false),
    }
    l.y += gap;
    // Sent as
    l.put(Rect::new(pad, l.y, w, label_h), Piece::Label("Sent as".into()), None);
    l.y += label_h;
    let pr = Rect::new(pad, l.y, w.min(m.px(260.0)), lh);
    l.put(pr, Piece::Pick, Some((Rect::new(pad, l.y - label_h, w, lh + label_h), Field::Sent.hit())));
    l.y += lh + gap;
    if let Some(label) = q.sent.extra_label() {
        let prefix = q.prefix_word().map(|p| PREFIX_LINE.replace("{prefix}", p));
        boxed(&mut l, Field::Extra, label, prefix, q.field_error(Field::Extra, snap));
    }
    // what agents can read, in view before Save: the notes, the kept headers, the test
    let block_top = block_top.unwrap_or(l.y);
    boxed(&mut l, Field::Notes, "Notes for the agent", Some(NOTES_HINT.into()), None);
    if !q.headers.is_empty() {
        l.put(Rect::new(pad, l.y, w, label_h), Piece::Label("Headers".into()), None);
        l.y += label_h;
        // the hint before the list, so it is read first
        l.lines(HEADERS_HINT, false);
        l.y += m.px(4.0);
        let bw = m.px(72.0);
        // each header whole (wrapped, never cut: agents read all of it), Remove at its right
        let tw = (w - bw - gap).max(m.px(40.0));
        let tchars = ((tw / (m.ui_small * 0.55)).max(8.0)) as usize;
        for (i, (name, value)) in q.headers.iter().enumerate() {
            let Ok(i) = u8::try_from(i) else { break };
            let b = Rect::new(pad + w - bw, l.y + m.px(1.0), bw, lh - m.px(2.0));
            l.put(b, Piece::Button(Field::Remove(i)), Some((b, Field::Remove(i).hit())));
            let top = l.y;
            for t in super::form_view::wrap(&format!("{name}: {value}"), tchars) {
                l.put(Rect::new(pad, l.y, tw, line_h), Piece::Header(t), None);
                l.y += line_h;
            }
            l.y = l.y.max(top + lh) + m.px(4.0);
        }
        l.y += gap;
    }
    if let Some((method, path)) = q.test.as_ref().filter(|_| q.tests_first()) {
        l.lines(&format!("Save tests {method} {path} first."), false);
        l.y += gap;
    }
    l.block = (block_top, l.y);
    // the folder box and the reads switch
    let cr = Rect::new(pad, l.y, w, line_h);
    l.put(cr, Piece::Check, Some((cr, Field::Folder.hit())));
    l.y += line_h;
    if !f.folder_usable() {
        l.lines(f.switch.reason(), false);
    }
    l.y += gap;
    let sr = Rect::new(pad, l.y, w, line_h);
    if q.proposed.is_some() {
        // no switch and no hit: a proposed key always asks before reads
        l.put(sr, Piece::ReadsAsk, None);
        l.y += line_h;
        l.lines(PROPOSED_READS_HINT, false);
    } else {
        l.put(sr, Piece::Switch, Some((sr, Field::Reads.hit())));
        l.y += line_h;
        l.lines(READS_HINT, false);
    }
    l.y += gap;
    // the footer: why Save is off, a refusal, the buttons
    let body_h = l.y;
    l.footer = true;
    l.y = m.px(4.0);
    if !q.notices.is_empty() {
        l.lines(&q.notices.join(" "), false);
        l.y += m.px(2.0);
    }
    if let Some(seen) = q.agents_see() {
        l.lines(&seen, false);
        l.y += m.px(2.0);
    }
    if let Some(msg) = &q.failure {
        l.lines(msg, true);
        l.y += m.px(2.0);
    } else if let Some((_, why)) = q.problem(snap) {
        l.lines(&why, false);
        l.y += m.px(2.0);
    }
    let bh = m.px(26.0);
    // each button as wide as its label needs (estimated: no shaping in the layout); when the
    // three do not fit in one row, Save takes a row of its own
    let need = |label: &str| label.chars().count() as f32 * m.ui * 0.6 + m.px(24.0);
    let save_w = need(save_label(q.saving, q.tests_first()));
    let (adv_w, cancel_w) = (need("Advanced..."), need("Cancel"));
    let rows: Vec<Vec<(Field, f32)>> = if save_w + adv_w + cancel_w + gap * 2.0 <= w {
        vec![vec![(Field::Save, save_w), (Field::Advanced, adv_w), (Field::Cancel, cancel_w)]]
    } else {
        vec![vec![(Field::Save, save_w)], vec![(Field::Advanced, adv_w), (Field::Cancel, cancel_w)]]
    };
    for row in rows {
        // the row's spare room shared out, so the buttons fill it
        let total: f32 = row.iter().map(|(_, bw)| *bw).sum::<f32>() + gap * (row.len() as f32 - 1.0);
        let k = (w / total.max(1.0)).max(0.0);
        let mut x = pad;
        for (b, bw) in &row {
            let r = Rect::new(x, l.y, bw * k, bh);
            l.put(r, Piece::Button(*b), Some((r, b.hit())));
            x += bw * k + gap * k;
        }
        l.y += bh + m.px(6.0);
    }
    l.y += m.px(4.0);
    (l.out, body_h, l.y, l.block)
}

// -------------------------------------------------------------------- the view's calls

fn form(wb: &Workbench) -> Option<&QuickForm> {
    wb.agent.custom.vault.quick.as_ref()
}

fn form_mut(wb: &mut Workbench) -> Option<&mut QuickForm> {
    st(wb).quick.as_mut()
}

/// Is the Add key form open?
pub fn is_open(wb: &Workbench) -> bool {
    form(wb).is_some()
}

/// The form has the keyboard: a control is focused, or Escape just left one.
pub fn has_focus(wb: &Workbench) -> bool {
    form(wb).is_some_and(|q| q.focus.is_some() || q.armed)
}

/// The focus goes elsewhere in the view.
pub fn blur(wb: &mut Workbench) {
    if let Some(q) = form_mut(wb) {
        q.set_focus(None);
    }
}

/// Tab from the view's list: the form's first stop (Shift+Tab: its last).
pub fn enter(wb: &mut Workbench, back: bool) {
    let folder = facts(wb).folder_usable();
    if let Some(q) = form_mut(wb) {
        q.set_focus(None);
        q.walk(folder, if back { -1 } else { 1 });
    }
}

/// Scroll the form by `dy` (the wheel over it).
pub fn scroll_by(wb: &mut Workbench, dy: f32) {
    if let Some(q) = form_mut(wb) {
        q.scroll = (q.scroll + dy).clamp(0.0, (q.content_h - q.area_h).max(0.0));
    }
}

/// The form's height: 0 without a form; at most `max`.
pub fn height(wb: &Workbench, max: f32) -> f32 {
    let Some(q) = form(wb) else { return 0.0 };
    let f = facts(wb);
    let w = if q.width > 0.0 { q.width } else { wb.m.px(300.0) };
    let (_, body, footer, _) = layout(q, &f, wb.agent.custom.vault.snap.as_deref(), &wb.m, w);
    (body + footer).min(max.max(footer))
}

/// The rect of the control `id` of the form `form` when it is open and was painted in this frame
/// (an anchored pick follows it; None: the pick closes).
pub fn anchor_of(wb: &Workbench, form_id: u64, id: &str) -> Option<Rect> {
    let q = form(wb)?;
    let f = Field::of(id)?;
    (q.id == form_id && q.painted == wb.frame_count).then(|| q.rects.iter().find(|(x, _)| *x == f).map(|(_, r)| *r)).flatten()
}

/// Paint the form in `area` (its [`height`]); returns its hit targets. `focused`: the view has
/// the keyboard.
pub fn paint(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, area: Rect, focused: bool) -> Vec<(Rect, FHit)> {
    let f = facts(wb);
    let snap = wb.agent.custom.vault.snap.clone();
    let frame = wb.frame_count;
    let m = wb.m;
    let th = wb.theme.clone();
    let Some(q) = form_mut(wb) else { return Vec::new() };
    q.width = area.w;
    q.painted = frame;
    q.sync_controls(focused);
    // a proposed form's host: cut by the measured width of the font it is painted in (the
    // editor's font may be wide or proportional), never clipped
    q.host_cut = match q.proposed.as_ref().and_then(|_| block_of(q, snap.as_deref()).host) {
        Some(host) => {
            let room = host_room(&m, area.w);
            match q.host_cut.take() {
                Some(c) if c.0 == host && (c.1 - room).abs() < 0.5 => Some(c),
                _ => {
                    let rows = measured_host_rows(cx, &host, m.ui_small, room);
                    Some((host, room, rows))
                }
            }
        }
        None => None,
    };
    let (pieces, content_h, footer_h, block) = layout(q, &f, snap.as_deref(), &m, area.w);
    let body = Rect::new(area.x, area.y, area.w, (area.h - footer_h).max(0.0));
    let foot = Rect::new(area.x, body.bottom(), area.w, area.bottom() - body.bottom());
    q.body = body;
    q.area_h = body.h;
    q.content_h = content_h;
    // keep the focus in view, once per focus change
    if q.scrolled_for != q.focus {
        q.scrolled_for = q.focus;
        let target = q.focus.and_then(|fo| pieces.iter().filter(|p| !p.footer).find_map(|p| p.hit.as_ref().filter(|(_, h)| field_of(h) == Some(fo)).map(|(r, _)| *r)));
        if let Some(r) = target {
            if r.y < q.scroll {
                q.scroll = r.y;
            } else if r.bottom() > q.scroll + body.h {
                q.scroll = r.bottom() - body.h + m.px(4.0);
            }
        }
    }
    // after a paste: what agents can see starts at the top of the body
    if q.scroll_to_block {
        q.scroll_to_block = false;
        q.scrolled_for = q.focus;
        q.scroll = block.0;
    }
    q.scroll = q.scroll.clamp(0.0, (content_h - body.h).max(0.0));
    // Save waits until every row of the block was painted in view at least once
    if q.unseen {
        let view = (q.scroll, q.scroll + body.h);
        if !q.views.contains(&view) {
            q.views.push(view);
        }
        let rows = pieces.iter().filter(|p| !p.footer && p.rect.y >= block.0 && p.rect.bottom() <= block.1 + 0.5);
        let shown = |p: &Placed| q.views.iter().any(|(top, bottom)| p.rect.y >= top - 0.5 && p.rect.bottom() <= bottom + 0.5);
        if rows.clone().all(shown) {
            q.unseen = false;
            q.views.clear();
        }
    }
    let (scroll, hover, focus, saving) = (q.scroll, q.hover.clone(), q.focus, q.saving);
    let at = |r: Rect, footer: bool| if footer { Rect::new(area.x + r.x, foot.y + r.y, r.w, r.h) } else { Rect::new(area.x + r.x, area.y + r.y - scroll, r.w, r.h) };
    let input_st = view_kit::input_style(&th, &m);
    let problem = q.problem(snap.as_deref()).is_some();
    let mut hits = Vec::new();
    let mut rects = Vec::new();
    for p in &pieces {
        let clip = if p.footer { foot } else { body };
        let r = at(p.rect, p.footer);
        if let Some((h, hit)) = &p.hit {
            let h = at(*h, p.footer);
            if let Some(fo) = field_of(hit) {
                rects.push((fo, if matches!(p.piece, Piece::Input(_)) || matches!(p.piece, Piece::Pick) { r } else { h }));
            }
            if h.intersects(&clip) {
                hits.push((h.intersect(&clip), hit.clone()));
            }
        }
        if !r.intersects(&clip) {
            continue;
        }
        scene.push_clip(clip);
        let hovered = p.hit.as_ref().is_some_and(|(_, h)| hover.as_ref() == Some(h));
        match &p.piece {
            Piece::Title(t) => {
                scene.fill_rect(r, th.section_header_bg);
                let l = view_kit::ellipsize(cx, t, crate::workbench::UI_SEMIBOLD, m.ui_small, r.w - m.px(28.0), th.section_header_fg);
                scene.draw_text_line(&l, Point::new(r.x + m.px(20.0), r.y), r.h);
            }
            Piece::Label(t) | Piece::Hint(t) => line(scene, cx, t, m.ui_small, th.desc_fg, r),
            Piece::Error(t) => line(scene, cx, t, m.ui_small, th.error_fg, r),
            Piece::Header(t) => line(scene, cx, t, m.ui_small, th.fg, r),
            Piece::Host(t) => {
                // whole: no ellipsis (the row was cut by character to fit)
                let l = cx.text().shape(t, FontId::MONO, m.ui_small, th.fg);
                scene.push_clip(r);
                scene.draw_text_line(&l, Point::new(r.x, r.y), r.h);
                scene.pop_clip();
            }
            Piece::Warn(t) => line(scene, cx, t, m.ui_small, th.state_warning, r),
            Piece::ReadsAsk => line(scene, cx, PROPOSED_READS, m.ui_small, th.fg, r),
            Piece::Input(Field::Key) => {
                let Some(q) = form_mut(wb) else { continue };
                q.key.style = input_st;
                q.key.paint(scene, cx, r);
            }
            Piece::Input(fo) => {
                let Some(q) = form_mut(wb) else { continue };
                // an emptied Address box under a refusal shows no placeholder (it reads as a value)
                let refused = q.address_line.as_ref().is_some_and(|(_, e)| *e);
                if *fo == Field::Address {
                    q.address.placeholder = if refused { String::new() } else { ADDRESS_PLACEHOLDER.into() };
                }
                if let Some(i) = q.input_mut(*fo) {
                    i.style = input_st;
                    i.paint(scene, cx, r);
                }
            }
            Piece::Pick => {
                let fill = if hovered { th.list_hover_bg } else { th.input_bg };
                scene.rect(r, RectStyle { fill, border_color: th.input_border, border_width: 1.0, radius: m.px(6.0) });
                let label = form(wb).map_or("", |q| q.sent.label());
                line(scene, cx, &format!("{label} \u{25be}"), m.ui, th.input_fg, Rect::new(r.x + m.px(8.0), r.y, r.w - m.px(12.0), r.h));
                if focused && focus == Some(Field::Sent) {
                    view_kit::focus_ring(scene, &th, &m, r, m.px(6.0));
                }
            }
            Piece::Check => {
                let (on, usable) = (form(wb).is_some_and(|q| q.folder) && f.folder_usable(), f.folder_usable());
                let b = Rect::new(r.x, r.y + (r.h - m.px(16.0)) * 0.5, m.px(16.0), m.px(16.0));
                let (fill, border) = if on { (th.input_option_active_bg, th.input_option_active_border) } else { (th.input_bg, th.input_border) };
                let fade = |c: ferrum_gfx::Color| if usable { c } else { c.fade(0.5) };
                scene.rect(b, RectStyle { fill: fade(if hovered && usable { fill.lerp(th.fg, 0.08) } else { fill }), border_color: fade(border), border_width: 1.0, radius: m.px(4.0) });
                if on {
                    view_kit::draw_glyph(scene, Glyph::Check, b, th.input_fg);
                }
                if focused && focus == Some(Field::Folder) {
                    view_kit::focus_ring(scene, &th, &m, b, m.px(4.0));
                }
                let tx = b.right() + m.px(6.0);
                line(scene, cx, "Let agents in this folder use it", m.ui_small, fade(th.fg), Rect::new(tx, r.y, (r.right() - tx).max(0.0), r.h));
            }
            Piece::Switch => {
                let on = form(wb).is_some_and(|q| q.reads);
                let sw = Rect::new(r.right() - m.px(40.0), r.y, m.px(40.0), m.px(22.0));
                line(scene, cx, "Reads without asking", m.ui_small, th.fg, Rect::new(r.x, r.y, (sw.x - r.x - m.px(8.0)).max(0.0), r.h));
                view_kit::paint_switch_enabled(scene, &th, &m, sw, on, !saving);
                if focused && focus == Some(Field::Reads) {
                    view_kit::focus_ring(scene, &th, &m, sw, sw.h * 0.5);
                }
            }
            Piece::Button(b) => {
                let has_test = form(wb).is_some_and(|q| q.tests_first());
                let (label, enabled) = match b {
                    Field::Save => (save_label(saving, has_test), !problem && !saving),
                    Field::Remove(_) => ("Remove", !saving),
                    Field::Advanced => ("Advanced...", !saving),
                    _ => ("Cancel", true),
                };
                super::form_view::secondary_button(scene, cx, &th, &m, r, label, hovered, enabled);
                if focused && focus == Some(*b) {
                    view_kit::focus_ring(scene, &th, &m, r, m.px(8.0));
                }
            }
        }
        scene.pop_clip();
    }
    if let Some(q) = form_mut(wb) {
        q.rects = rects;
    }
    hits
}

/// Save's label: "Save and test" when a pasted `GET` gave a test request.
fn save_label(saving: bool, test: bool) -> &'static str {
    match (saving, test) {
        (true, _) => "Saving...",
        (false, true) => "Save and test",
        (false, false) => "Save",
    }
}

/// One line of text in `r`, cut with an ellipsis where it does not fit.
fn line(scene: &mut Scene, cx: &mut Cx, t: &str, size: f32, col: ferrum_gfx::Color, r: Rect) {
    let l = view_kit::ellipsize(cx, t, FontId::UI, size, r.w.max(0.0), col);
    scene.push_clip(r);
    scene.draw_text_line(&l, Point::new(r.x, r.y), r.h);
    scene.pop_clip();
}

// -------------------------------------------------------------------- input

/// Keys and text while the form has the keyboard ([`has_focus`]); a click inside the focused
/// box places its caret. True when the form used the event.
pub fn event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let f = facts(wb);
    let folder = f.folder_usable();
    let Some(q) = form_mut(wb) else { return false };
    q.sync_controls(true);
    let saving = q.saving;
    if let Event::MouseDown { pos, .. } = ev {
        // the focused box's rect of the last paint (a box scrolled out of the body is not
        // painted, and its control keeps the rect of an older paint)
        let inside = q.body.contains(*pos)
            && q.focus.filter(|f| matches!(f, Field::Key | Field::Name | Field::Address | Field::Extra | Field::Notes)).and_then(|f| q.rects.iter().find(|(x, _)| *x == f).map(|(_, r)| *r)).is_some_and(|r| r.contains(*pos));
        if !inside {
            return false;
        }
        match q.focus {
            Some(Field::Key) => {
                let _ = q.key.event(ev, cx);
            }
            Some(fo) => {
                if let Some(i) = q.input_mut(fo) {
                    let _ = i.event(ev, cx);
                }
            }
            None => {}
        }
        return true;
    }
    let Event::KeyDown { key, mods, .. } = ev else {
        return match ev {
            Event::TextInput(_) | Event::ImePreedit { .. } if q.focus.is_some() && !saving => edit(wb, ev, cx),
            _ => false,
        };
    };
    let done = |cx: &mut Cx| {
        cx.request_redraw();
        true
    };
    match key {
        Key::Escape => {
            if q.focus.is_some() {
                q.set_focus(None);
                q.armed = true;
            } else {
                cancel(wb, cx);
            }
            return done(cx);
        }
        Key::Tab => {
            q.walk(folder, if mods.shift { -1 } else { 1 });
            return done(cx);
        }
        _ => {}
    }
    let Some(focus) = q.focus else {
        // Escape left the field: other keys go back to the view
        q.armed = false;
        return false;
    };
    let used = match (focus, key) {
        (Field::Name | Field::Address | Field::Extra | Field::Notes | Field::Key, _) if !saving => edit(wb, ev, cx),
        (Field::Remove(i), Key::Enter | Key::Space) => {
            if let Some(q) = form_mut(wb).filter(|q| !q.saving) {
                q.remove_header(i);
            }
            done(cx)
        }
        (Field::Sent, Key::Space | Key::Enter) => {
            open_sent_pick(wb, cx);
            done(cx)
        }
        (Field::Folder, Key::Space) => {
            if folder && let Some(q) = form_mut(wb) {
                q.folder = !q.folder;
            }
            done(cx)
        }
        (Field::Reads, Key::Space) => {
            if let Some(q) = form_mut(wb).filter(|q| !q.saving && q.proposed.is_none()) {
                q.reads = !q.reads;
            }
            done(cx)
        }
        (Field::Save, Key::Enter | Key::Space) => {
            save(wb, cx);
            done(cx)
        }
        (Field::Advanced, Key::Enter | Key::Space) => {
            advanced(wb, cx);
            done(cx)
        }
        (Field::Cancel, Key::Enter | Key::Space) => {
            cancel(wb, cx);
            done(cx)
        }
        (_, Key::Enter) => {
            if let Some(q) = form_mut(wb) {
                q.walk(folder, 1);
            }
            done(cx)
        }
        _ => false,
    };
    // Up and Down stay in the form (they never move the list's selection)
    used || matches!(key, Key::Up | Key::Down)
}

/// An edit of the focused box: the control takes it; a plain box is judged (a key goes to the Key
/// box); Enter in a box moves on, in the Key box saves.
fn edit(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let folder = facts(wb).folder_usable();
    let Some(q) = form_mut(wb) else { return false };
    let Some(focus) = q.focus else { return false };
    // A latched box stores no text: every edit event in it is used up. Typed text (one
    // character or many in one event) goes to the Key box up to its first white space when
    // the key went there, else nowhere; Backspace clears the latch (so does the focus leaving:
    // `set_focus`).
    if let Some(mut l) = q.latch.filter(|l| l.field == focus) {
        if matches!(ev, Event::KeyDown { key: Key::Backspace, .. }) {
            q.latch = None;
            if focus == Field::Address {
                q.address_line = None;
            }
        } else {
            let text = match ev {
                Event::TextInput(s) => Some(Zeroizing::new(s.clone())),
                _ => typed_char(ev).map(Zeroizing::new),
            };
            // (a command arriving here is dropped whole: no word of it goes to the Key box)
            if let Some(t) = text.filter(|t| !curl::looks_like_curl(t))
                && let Some(head) = l.take(&t)
            {
                q.key.paste(head);
            }
            q.latch = Some(l);
        }
        cx.request_redraw();
        return true;
    }
    // Text that arrives in one event (a paste, Ctrl+V, a platform's text event of more than one
    // character) is looked at before any box takes it, line breaks kept: a command is read in
    // this event and never reaches a box, so no frame paints it and no undo step holds it.
    if let Some(incoming) = arriving(ev, cx) {
        if incoming.len() > curl::MAX_PASTE {
            if let Some(i) = q.input_mut(focus) {
                i.wipe();
            }
            q.clear_pasted();
            q.address_line = Some((curl::CurlError::TooLong.sentence().to_string(), true));
            cx.request_redraw();
            return true;
        }
        if curl::looks_like_curl(&incoming) {
            q.read_paste(focus, &incoming);
            cx.request_redraw();
            return true;
        }
        if matches!(ev, Event::KeyDown { .. })
            && let Some(i) = q.input_mut(focus)
        {
            // Ctrl+V in a plain box: the text read once above goes in (the control would read
            // the clipboard again); the Key box's own Ctrl+V reads it as it always did
            i.insert(&incoming);
            q.line = None;
            q.failure = None;
            q.after_edit(focus, false);
            cx.request_redraw();
            return true;
        }
    }
    // typed text: any text event that is not the clipboard's (one character or an IME's or an
    // auto-typer's several)
    let typed = matches!(ev, Event::TextInput(_)) || typed_char(ev).is_some();
    let resp = if focus == Field::Key {
        q.key.event(ev, cx)
    } else if let Some(i) = q.input_mut(focus) {
        i.event(ev, cx)
    } else {
        return false;
    };
    if resp.changed {
        q.line = None;
        q.failure = None;
        if focus != Field::Key {
            q.after_edit(focus, typed);
        }
    }
    if resp.submitted {
        if focus == Field::Key {
            save(wb, cx);
        } else if let Some(q) = form_mut(wb) {
            q.walk(folder, 1);
        }
    }
    cx.request_redraw();
    resp.handled || resp.changed || resp.submitted
}

/// The text an event brings at once: a platform text event of more than one character, or the
/// clipboard's on Ctrl+V (read once, here). Zeroized when dropped. One character is typing.
fn arriving(ev: &Event, cx: &mut Cx) -> Option<Zeroizing<String>> {
    match ev {
        Event::TextInput(s) if s.chars().count() > 1 => Some(Zeroizing::new(s.clone())),
        Event::KeyDown { key: Key::Char('v'), mods, .. } if mods.cmd() => cx.clipboard_get().map(Zeroizing::new),
        _ => None,
    }
}

/// The one character an event types (a key with text and no command modifier, or a platform
/// text event of one character).
fn typed_char(ev: &Event) -> Option<String> {
    match ev {
        Event::KeyDown { text: Some(t), mods, .. } if !mods.has_command_mods() && t.chars().count() == 1 => Some(t.clone()),
        Event::TextInput(s) if s.chars().count() == 1 => Some(s.clone()),
        _ => None,
    }
}

/// A click on a hit of the form (the view gives the keyboard to the form first).
pub fn click(wb: &mut Workbench, cx: &mut Cx, h: &FHit) {
    let folder = facts(wb).folder_usable();
    let Some(fo) = field_of(h) else { return };
    let saving = form(wb).is_some_and(|q| q.saving);
    if let Some(q) = form_mut(wb) {
        q.set_focus(Some(fo));
    }
    if saving {
        return;
    }
    match fo {
        Field::Sent => open_sent_pick(wb, cx),
        Field::Folder => {
            if folder && let Some(q) = form_mut(wb) {
                q.folder = !q.folder;
            }
        }
        Field::Reads => {
            if let Some(q) = form_mut(wb).filter(|q| q.proposed.is_none()) {
                q.reads = !q.reads;
            }
        }
        Field::Save => save(wb, cx),
        Field::Advanced => advanced(wb, cx),
        Field::Cancel => cancel(wb, cx),
        Field::Remove(i) => {
            if let Some(q) = form_mut(wb) {
                q.remove_header(i);
            }
        }
        _ => {}
    }
    cx.request_redraw();
}

/// The tooltip of a hit: none (every control has its label).
pub fn tooltip(_wb: &Workbench, _h: &FHit) -> Option<String> {
    None
}

/// "Sent as": a pick anchored to the row (a picker opens where it was clicked), the Quick Pick when
/// the row is not on screen.
fn open_sent_pick(wb: &mut Workbench, cx: &mut Cx) {
    let Some(q) = form(wb) else { return };
    let id = q.id;
    let items: Vec<QuickItem> = [Sent::Bearer, Sent::Basic, Sent::BasicUser, Sent::Header, Sent::Query]
        .into_iter()
        .map(|s| QuickItem { label: s.label().to_string(), id: s.word().to_string(), detail: if s == q.sent { "current".into() } else { String::new() }, ..Default::default() })
        .collect();
    let pick = move |wb: &mut Workbench, cx: &mut Cx, it: &QuickItem| {
        let s = [Sent::Bearer, Sent::Basic, Sent::BasicUser, Sent::Header, Sent::Query].into_iter().find(|s| s.word() == it.id);
        if let (Some(q), Some(s)) = (form_mut(wb).filter(|q| q.id == id), s) {
            q.set_sent(s);
            // the second box is the next stop when there is one
            if s.extra_label().is_some() {
                q.set_focus(Some(Field::Extra));
            }
        }
        cx.request_redraw();
    };
    match anchor_of(wb, id, Field::Sent.id()) {
        Some(anchor) => {
            crate::dropdown::open(wb, anchor, None, items, Box::new(pick));
            if let Some(d) = wb.dropdown.as_mut() {
                d.form_button = Some((id, Field::Sent.id().to_string()));
            }
            cx.request_redraw();
        }
        None => super::pick(wb, "Sent as", items, pick),
    }
}

// -------------------------------------------------------------------- commands

/// `vault.addKey`: the form at the top of the Vault view, the Name box focused. The command
/// takes no arguments: a key binding opens the form and never fills or sends it.
pub fn open(wb: &mut Workbench, cx: &mut Cx) {
    if super::unlock::guest(wb) {
        wb.notify(Level::Info, super::unlock::GUEST);
        return;
    }
    super::ensure_started(wb);
    if let Some(q) = form_mut(wb) {
        q.set_focus(Some(Field::Name));
        super::show(wb, cx);
        return;
    }
    // a template form with changes asks first (Discard / Cancel)
    forms::close_then(wb, cx, |wb, cx| {
        let c = st(wb);
        c.quick = Some(QuickForm::new());
        wb.agent.custom.form = None;
        super::show(wb, cx);
    });
}

/// The click of a proposal's row:
/// Add key filled from the checked proposal `p`, with an empty Key box and the focus on the
/// Address box. In this order: the open form is this row's own: it is only shown (nothing is
/// replaced or wiped); a form holds typed text (Add key, unless it is a proposed form the user
/// has not touched, or the template form with changes): [`REPLACE_TITLE`] first, Cancel the
/// default; else the old form is closed (its boxes wiped) and a new one opens at once.
pub fn open_proposed(wb: &mut Workbench, cx: &mut Cx, p: &propose::Checked, agent: Proposer, row: u64) {
    if super::unlock::guest(wb) {
        wb.notify(Level::Info, super::unlock::GUEST);
        return;
    }
    super::ensure_started(wb);
    if let Some(q) = form_mut(wb).filter(|q| q.proposed.as_ref().is_some_and(|x| x.row == row)) {
        if q.focus.is_none() {
            q.set_focus(Some(Field::Address));
        }
        super::show(wb, cx);
        super::propose::opened(wb, row);
        return;
    }
    let p = p.clone();
    let fill = move |wb: &mut Workbench, cx: &mut Cx| {
        // the door again, and the row still holds its proposal (after a question the user may
        // have dismissed it, or the window may have lost the door): else nothing is wiped
        if !super::propose::may_open(wb, row) {
            cx.request_redraw();
            return;
        }
        close(wb);
        let c = st(wb);
        c.form = None;
        c.quick = Some(QuickForm::from_proposal(&p, agent, row));
        wb.agent.custom.form = None;
        super::show(wb, cx);
        // the row says Opened now that the form opened (never at a cancelled question)
        super::propose::opened(wb, row);
        cx.request_redraw();
    };
    let typed = form(wb).is_some_and(|q| q.changed() && !q.untouched());
    let template = st(wb).form.as_ref().is_some_and(|f| f.changed());
    if !typed && !template {
        fill(wb, cx);
        return;
    }
    let old = form(wb).map(|q| q.id);
    let m = crate::modal::Modal::new(REPLACE_TITLE, REPLACE_DETAIL, &["Replace", "Cancel"], 1, move |wb, cx, c| {
        // the forms the question was about, and no save of them in flight
        let saving = form(wb).is_some_and(|q| q.saving) || st(wb).form.as_ref().is_some_and(|f| f.saving);
        let same = form(wb).map(|q| q.id) == old;
        if c == 0 && same && !saving {
            fill(wb, cx);
        } else if c == 0 && saving {
            wb.notify(Level::Info, REPLACE_SAVING);
        }
    });
    super::show_modal(wb, m);
}

/// Close the form: the key is wiped as the form drops.
pub fn close(wb: &mut Workbench) {
    if let Some(q) = st(wb).quick.as_mut() {
        q.wipe_all();
    }
    st(wb).quick = None;
}

fn cancel(wb: &mut Workbench, cx: &mut Cx) {
    close(wb);
    cx.request_redraw();
}

/// Save: the boxes are judged, a first problem is said (the focus goes to its box), the vault is
/// opened when it must be, then one `QuickAdd`.
fn save(wb: &mut Workbench, cx: &mut Cx) {
    let snap = wb.agent.custom.vault.snap.clone();
    let Some(q) = form_mut(wb) else { return };
    if q.saving {
        return;
    }
    for f in [Field::Name, Field::Address, Field::Extra, Field::Notes] {
        q.judge(f);
    }
    if let Some((field, _)) = q.problem(snap.as_deref()) {
        if field != Field::Key || q.key.is_empty() {
            q.set_focus(Some(field));
        }
        return;
    }
    q.failure = None;
    let id = q.id;
    super::unlock::with_vault(wb, cx, move |wb, cx| send_add(wb, cx, id));
}

fn send_add(wb: &mut Workbench, cx: &mut Cx, id: u64) {
    let f = facts(wb);
    let snap = wb.agent.custom.vault.snap.clone();
    let Some(q) = form_mut(wb).filter(|q| q.id == id && !q.saving) else { return };
    // the vault's own answer to what is typed (the snapshot may have moved while it unlocked)
    if let Some((field, why)) = q.problem(snap.as_deref()) {
        q.failure = Some(why);
        q.set_focus(Some(field));
        return;
    }
    let reads = q.reads;
    let (template, secrets, plain) = match q.template(reads) {
        Ok(x) => x,
        Err(e) => {
            q.failure = Some(sentence(&e));
            return;
        }
    };
    let name = template.name.clone();
    let folder = if q.folder && f.folder_usable() { f.folder.clone() } else { None };
    // a pasted GET gave a test request: Save and test (`test_first`, as Add Instance's)
    let test_first = template.test.is_some();
    q.saving = true;
    cx.request_redraw();
    send(wb, Command::QuickAdd { template, secrets, plain, folder, seen: None, test_first }, move |wb, cx, r| finished(wb, cx, id, &name, r));
}

/// The answer of `QuickAdd`.
fn finished(wb: &mut Workbench, cx: &mut Cx, id: u64, name: &str, r: Result<Outcome, Failure>) {
    let Some(q) = form_mut(wb).filter(|q| q.id == id) else { return };
    q.saving = false;
    let proposed = q.proposed.is_some();
    match r {
        Ok(Outcome::NeedsReview { .. }) => {
            q.failure = Some(REVIEW_FIRST.to_string());
            wb.run_command(cx, "vault.confirmSettings", &json!({}));
        }
        Ok(Outcome::TestFailed { pending, test }) => test_failed(wb, id, name.to_string(), pending, &test),
        Ok(_) => {
            close(wb);
            st(wb).tree.select_request = Some(format!("t:{name}"));
            wb.notify(Level::Info, &if proposed { PROPOSED_SAVED } else { SAVED }.replace("{name}", name));
        }
        Err(f) => {
            q.failure = Some(sentence(&f.message));
        }
    }
    cx.request_redraw();
}

/// Save and test failed: the values wait in the service under `pending`. Save Anyway writes
/// them; Edit and Cancel (the default, and Escape) wipe them there and leave the form as it was
/// (Edit puts the focus in the Address box).
fn test_failed(wb: &mut Workbench, id: u64, name: String, pending: u64, test: &LastTest) {
    let said = match (test.status, &test.error) {
        (Some(s), _) => s.to_string(),
        (None, Some(e)) => e.clone(),
        (None, None) => "failed".into(),
    };
    let m = crate::modal::Modal::new(&format!("The test failed: {said}"), super::instances::NOTHING_SAVED, &["Save Anyway", "Edit", "Cancel"], 2, move |wb, cx, c| {
        let save = c == 0;
        if let Some(q) = form_mut(wb).filter(|q| q.id == id) {
            q.saving = save;
            if c == 1 {
                q.set_focus(Some(Field::Address));
            }
        }
        send(wb, Command::ResolvePending { pending, save }, move |wb, cx, r| {
            if save {
                finished(wb, cx, id, &name, r);
            }
        });
        cx.request_redraw();
    })
    .safe(1);
    super::show_modal(wb, m);
}

/// Advanced...: the template form on what the boxes hold. Nothing is saved; the key is not
/// carried over (it is never moved into a plain field).
fn advanced(wb: &mut Workbench, cx: &mut Cx) {
    let Some(q) = form(wb) else { return };
    let mut t = forms::TemplateForm::new();
    // a plain box that held a key was emptied when it was left, so what is read here is not one
    let name = q.final_name();
    if model::check_quick_name(&name).is_ok() {
        t.draft.name = name;
    }
    let address = q.address.text().trim().to_string();
    // only an address the quick form itself accepts: one with a key in its host or path would
    // be written where agents can read it (the template form's own check is looser)
    let mut dropped = false;
    if !address.is_empty() {
        if model::check_quick_address(&address, false).is_ok() {
            t.draft.base_url = address;
        } else {
            dropped = true;
        }
    }
    t.draft.has_projects = false;
    let mut env = model::Environment::new("default");
    // a proposed form: reads ask, and the mark goes with the draft
    env.reads = if q.reads && q.proposed.is_none() { Reads::Allow } else { Reads::Ask };
    t.draft.environments = vec![env];
    t.draft.proposed = q.proposed.as_ref().map(|p| Proposed { agent: p.agent, on: p.on.clone(), used: false });
    let extra = q.extra.text().trim().to_string();
    t.draft.auth = match q.sent {
        Sent::Bearer | Sent::Basic | Sent::BasicUser => q.auth(&extra),
        Sent::Header if model::check_header_name(&extra).is_ok() => q.auth(&extra),
        Sent::Header => Auth::Header { header: HEADER_DEFAULT.into(), prefix: None, value: "value".into() },
        Sent::Query if !extra.is_empty() && extra.bytes().all(model::query_param_byte) => q.auth(&extra),
        Sent::Query => Auth::Query { param: PARAM_DEFAULT.into(), value: "value".into() },
    };
    // the pasted parts in view (a key-shaped note was wiped when the box was left)
    q.add_pasted(&mut t.draft);
    if q.proposed.is_some() {
        t.draft.test = None;
    }
    t.rev += 1;
    let had_key = !q.key.is_empty();
    let held_key = dropped && q.field_error(Field::Address, wb.agent.custom.vault.snap.as_deref()).is_some_and(|e| e == model::KEY_SHAPED || e == model::ADDRESS_PATH_KEY);
    forms::open_prepared(wb, cx, t);
    // the Add key form went with the template form's opening (it replaces it); the key with it
    if st(wb).form.is_some() {
        close(wb);
        if had_key {
            wb.notify(Level::Info, KEY_NOT_CARRIED);
        }
        if held_key {
            wb.notify(Level::Info, ADDRESS_NOT_CARRIED);
        }
    }
}

/// The single connection a row key (`t:<name>`) names: its template and the reference of its one
/// instance. None: not a template, no such one, or it has projects or several environments
/// (those keep the full forms).
fn single_of(wb: &Workbench, a: &Value) -> Option<(String, String)> {
    let key = a.get("key").and_then(Value::as_str).map(str::to_string).or_else(|| wb.agent.custom.vault.tree.selected.clone())?;
    let name = key.strip_prefix("t:")?;
    let t = wb.agent.custom.vault.snap.as_deref()?.connections.template(name).filter(|t| model::is_single(t))?;
    Some((name.to_string(), format!("{}/{}", t.name, t.environments[0].name)))
}

/// The question before Remove: its title and what it says goes.
pub const REMOVE_TITLE: &str = "Remove {name}?";
pub const REMOVE_DETAIL: &str = "Its key is deleted from the vault, and agents can no longer use it. This cannot be undone.";

/// `vault.changeKey {"key": "t:<name>"}`: the masked box alone, through Replace Keys of the
/// connection's one instance (the old key kept as previous). Neither key is shown.
fn change_key(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some((_, reference)) = single_of(wb, a) else { return };
    wb.run_command(cx, "vault.replaceKeys", &json!({"key": format!("i:{reference}")}));
}

/// `vault.removeKey {"key": "t:<name>"}`: one question naming the connection; then its template,
/// instance, key and folder switches go in ONE service command (`DeleteTemplate`: one JSON write,
/// one vault write, all or nothing, and the switches leave `folders.json` with it).
fn remove_key(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some((name, _)) = single_of(wb, a) else {
        wb.notify(Level::Info, "Remove is for a key with one environment. Use Delete on the template.");
        return;
    };
    if super::pre_confirmed(wb, a) {
        super::actions::remove(wb, cx, super::actions::Removal::Template(name));
        return;
    }
    let message = REMOVE_TITLE.replace("{name}", &name);
    let m = crate::modal::Modal::new(&message, REMOVE_DETAIL, &["Remove", "Cancel"], 1, move |wb, cx, c| {
        if c == 0 {
            super::actions::remove(wb, cx, super::actions::Removal::Template(name));
        }
    })
    .irreversible(0);
    super::show_modal(wb, m);
}

/// Register this part's commands: `vault.addKey` is the palette's and a key binding's; its
/// row partners are hidden.
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    // (no argument is read: a key binding can open the form, never fill or send it)
    wb.commands.register(Cmd::new("vault.addKey", "Add Key", |wb, cx, _| open(wb, cx)).category("Vault"));
    wb.commands.register(Cmd::new("vault.changeKey", "Change Key...", change_key).hidden());
    wb.commands.register(Cmd::new("vault.removeKey", "Remove Key...", remove_key).hidden());
}

// -------------------------------------------------------------------- the dump

/// `/vault/quick`: null while the form is closed; else each box's text (the Key box: only
/// whether it holds something), the focus, the lines and the rects of the last paint.
pub fn dump(wb: &Workbench) -> Value {
    let Some(q) = form(wb) else { return Value::Null };
    let f = facts(wb);
    let snap = wb.agent.custom.vault.snap.as_deref();
    let rj = |r: &Rect| json!([r.x, r.y, r.w, r.h]);
    let rect = |fo: Field| q.rects.iter().find(|(x, _)| *x == fo).map(|(_, r)| rj(r)).unwrap_or(Value::Null);
    let problem = q.problem(snap);
    // key-shaped text in a plain box (typed, not yet judged; a key in an address's path) is
    // never printed: a fixed marker stands for it
    let hides = |fo: Field| {
        let t = q.input(fo).map_or("", |i| i.text());
        // (Notes by their pieces: an example line is one long word)
        q.flagged(fo) || (fo != Field::Notes && key_word(t).is_some()) || (fo == Field::Notes && notes_suspicious(t)) || q.field_error(fo, snap).is_some_and(|e| e == model::KEY_SHAPED || e == model::ADDRESS_PATH_KEY)
    };
    let shown = |fo: Field, t: &str| {
        // the Address box is shown only as an address (anything else may be a key with no key's shape)
        let not_address = fo == Field::Address && !t.is_empty() && !{
            let l = t.trim_start().get(..8).unwrap_or(t).to_ascii_lowercase();
            l.starts_with("https://") || l.starts_with("http://")
        };
        if hides(fo) || not_address { MASK.to_string() } else { t.to_string() }
    };
    json!({
        "id": q.id,
        "focus": q.focus.map(Field::id),
        "name": {"value": shown(Field::Name, q.name.text()), "saved_as": shown(Field::Name, &q.final_name()), "error": q.field_error(Field::Name, snap), "rect": rect(Field::Name)},
        "address": {"value": shown(Field::Address, q.address.text()), "error": q.field_error(Field::Address, snap), "line": q.address_line.as_ref().map(|(t, _)| t), "line_error": q.address_line.as_ref().is_some_and(|(_, e)| *e), "rect": rect(Field::Address)},
        "notes": {"value": shown(Field::Notes, q.notes.text()), "hint": NOTES_HINT, "rect": rect(Field::Notes)},
        "headers": q.headers.iter().enumerate().map(|(i, (n, v))| json!({"name": n, "value": v, "remove": u8::try_from(i).map_or(Value::Null, |i| rect(Field::Remove(i)))})).collect::<Vec<_>>(),
        "headers_hint": (!q.headers.is_empty()).then_some(HEADERS_HINT),
        "test": q.test.as_ref().map(|(m, p)| json!({"method": m, "path": p})),
        "key": {"filled": !q.key.is_empty(), "rect": rect(Field::Key)},
        "sent": {"value": q.sent.word(), "label": q.sent.label(), "rect": rect(Field::Sent)},
        "extra": q.sent.extra_label().map(|l| json!({"label": l, "value": shown(Field::Extra, q.extra.text()), "error": q.field_error(Field::Extra, snap), "rect": rect(Field::Extra)})),
        "prefix": q.prefix_word().map(|p| PREFIX_LINE.replace("{prefix}", p)),
        "folder": {"checked": q.folder && f.folder_usable(), "enabled": f.folder_usable(), "reason": f.switch.reason(), "rect": rect(Field::Folder)},
        "reads": if q.proposed.is_some() {
            json!({"on": false, "switch": false, "label": PROPOSED_READS, "hint": PROPOSED_READS_HINT, "rect": Value::Null})
        } else {
            json!({"on": q.reads, "switch": true, "hint": READS_HINT, "rect": rect(Field::Reads)})
        },
        "proposed": q.proposed.is_some(),
        "proposal": q.proposed.as_ref().map(|p| {
            let b = block_of(q, snap);
            let mut lines = vec![SENT_TO.to_string()];
            lines.extend(b.host.clone());
            lines.extend(b.over.as_ref().map(|(o, _)| o.clone()));
            lines.push(b.error.clone().unwrap_or_else(|| HOST_HINT.to_string()));
            let taken = snap.is_some_and(|s| s.connections.template(&q.final_name()).is_some());
            json!({
                "banner": [proposed_by(p.agent), PROPOSED_HINT],
                "row": p.row,
                "on": p.on,
                "untouched": q.untouched(),
                "host_rows": q.host_cut.as_ref().filter(|c| b.host.as_deref() == Some(c.0.as_str())).map(|c| c.2.clone()),
                "over": b.over.as_ref().map(|(t, port)| json!({"text": t, "warning": port})),
                "host": b.host,
                "lines": lines,
                "facts": b.facts.iter().map(|(t, w)| json!({"text": t, "warning": w})).collect::<Vec<_>>(),
                "name_hint": taken.then_some(NAME_TAKEN_HINT),
            })
        }),
        "line": q.line,
        "failure": q.failure,
        "save": {"enabled": problem.is_none() && !q.saving, "why": problem.map(|(_, w)| w), "label": save_label(q.saving, q.tests_first()), "rect": rect(Field::Save)},
        "advanced": {"rect": rect(Field::Advanced)},
        "cancel": {"rect": rect(Field::Cancel)},
        "body": rj(&q.body),
        "agents_see": q.agents_see(),
        "notices": q.notices,
        "saving": q.saving,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The banner names only an agent Ferrum knows; any other kind is "an agent" (propose key
    /// kind Ferrum does not know has no row in a chat, so it is tested here).
    #[test]
    fn the_banner_of_an_unknown_kind_says_an_agent() {
        assert_eq!(proposed_by(Proposer::ClaudeCode), "Proposed by Claude Code");
        assert_eq!(proposed_by(Proposer::Codex), "Proposed by Codex");
        assert_eq!(proposed_by(Proposer::Other), "Proposed by an agent");
    }

    /// The form's own guard (the parser has another): with a key in the path, no example and
    /// no test are taken, whatever the parsed command carries.
    #[test]
    fn a_key_in_the_path_takes_no_example_and_no_test_even_when_given() {
        let mut q = QuickForm::new();
        let p = curl::Parsed {
            base_url: "https://api.example.test".into(),
            auth: Auth::Bearer { token: "token".into() },
            secrets: vec![("token".into(), SecretValue::from_str_copy("sk-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5"))],
            plain: BTreeMap::new(),
            fixed_headers: Vec::new(),
            dropped_headers: false,
            path_key: true,
            example: Some("GET /bot7-x/getMe".into()),
            test: Some(("GET".into(), "/bot7-x/getMe".into())),
            more_keys: false,
        };
        q.take(p);
        assert_eq!((q.notes.text(), q.test.is_none()), ("", true));
        assert_eq!(q.address.text(), "https://api.example.test");
    }
}
