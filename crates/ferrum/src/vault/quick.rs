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
//! * Nothing here runs a timer: the caret is the controls' own, and the form repaints on events.

use super::form_view::FHit;
use super::{forms, send, st};
use crate::notify::Level;
use crate::quick_input::QuickItem;
use crate::secret_input::SecretInput;
use crate::view_kit::{self, Glyph};
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::ui::TextInput;
use ferrum_vault::model::{self, Auth, Reads};
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::{Command, Failure, Outcome, Snapshot};
use ferrum_gfx::{Cx, Event, FontId, Key, Point, Rect, RectStyle, Scene};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use zeroize::Zeroizing;

/// The hint under the switch.
pub const READS_HINT: &str = "Agents can read through this key without asking. Changes always ask.";
/// Reads run without asking unless the user turns the switch off.
pub const READS_DEFAULT: bool = true;
/// A key was typed or pasted into a plain box and the Key box was empty.
pub const KEY_MOVED: &str = "That looked like a key, so it was moved to the Key box.";
/// A key was typed or pasted into a plain box and the Key box already holds one.
pub const KEY_REMOVED: &str = "That looked like a key, so it was removed. The Key box already holds one.";
/// The text may hold a key, so the box is emptied.
pub const CURL_LATER: &str = "Type the address only, like https://api.example.com.";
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
/// The first box of the form, what the Name box is for.
const NAME_HINT: &str = "A short name you will say to the agent, like stage-azure.";
const ADDRESS_HINT: &str = "The base address, like https://api.example.com/v1. Requests go only there.";
const KEY_HINT: &str = "Kept in the vault. Agents never see it.";
/// The default name of the second box.
const HEADER_DEFAULT: &str = "X-API-Key";
const PARAM_DEFAULT: &str = "api_key";

/// How the key is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Bearer,
    Basic,
    Header,
    Query,
}

impl Sent {
    fn word(self) -> &'static str {
        match self {
            Sent::Bearer => "bearer",
            Sent::Basic => "basic",
            Sent::Header => "header",
            Sent::Query => "query",
        }
    }

    /// What the row shows.
    fn label(self) -> &'static str {
        match self {
            Sent::Bearer => "Bearer token",
            Sent::Basic => "Basic (user name and key)",
            Sent::Header => "A header",
            Sent::Query => "A query parameter",
        }
    }

    /// The label of the second box, none for a bearer token.
    fn extra_label(self) -> Option<&'static str> {
        match self {
            Sent::Bearer => None,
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
            Field::Folder => "folder",
            Field::Reads => "reads",
            Field::Save => "save",
            Field::Advanced => "advanced",
            Field::Cancel => "cancel",
        }
    }

    fn of(id: &str) -> Option<Field> {
        [Field::Name, Field::Address, Field::Key, Field::Sent, Field::Extra, Field::Folder, Field::Reads, Field::Save, Field::Advanced, Field::Cancel].into_iter().find(|f| f.id() == id)
    }

    fn hit(self) -> FHit {
        match self {
            Field::Save => FHit::Save,
            Field::Cancel => FHit::Cancel,
            f => FHit::Row(f.id().to_string()),
        }
    }
}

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

/// An open Add key form.
pub struct QuickForm {
    id: u64,
    name: TextInput,
    address: TextInput,
    /// The user name (Basic), the header's name or the query parameter's name.
    extra: TextInput,
    key: SecretInput,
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
            address: TextInput::new().with_placeholder("https://api.example.com/v1"),
            extra: TextInput::new(),
            key: SecretInput::new(),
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

    /// Something was typed (closing then loses it).
    pub fn changed(&self) -> bool {
        !self.name.text().is_empty() || !self.address.text().is_empty() || !self.extra.text().is_empty() || !self.key.is_empty()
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
            _ => None,
        }
    }

    fn input(&self, f: Field) -> Option<&TextInput> {
        match f {
            Field::Name => Some(&self.name),
            Field::Address => Some(&self.address),
            Field::Extra => Some(&self.extra),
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
        self.key.set_focused(on(Field::Key, focus));
    }

    /// The stops of Tab for a window whose folder switch can (`folder`) or cannot be used.
    fn stops(&self, folder: bool) -> Vec<Field> {
        let mut v = vec![Field::Name, Field::Address, Field::Key, Field::Sent];
        if self.sent.extra_label().is_some() {
            v.push(Field::Extra);
        }
        if folder {
            v.push(Field::Folder);
        }
        v.extend([Field::Reads, Field::Save, Field::Advanced, Field::Cancel]);
        v
    }

    /// Move the focus to `f`. A plain box that is left is judged first (a key typed there goes
    /// to the Key box).
    fn set_focus(&mut self, f: Option<Field>) {
        if let Some(old) = self.focus.filter(|o| Some(*o) != f) {
            self.judge(old);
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
        match f {
            Field::Name => model::looks_like_a_key(t, 32, model::env_name_byte),
            Field::Address => is_address_key(t),
            Field::Extra => match self.sent {
                Sent::Basic => model::looks_like_key(t),
                Sent::Header => model::looks_like_a_key(t, 64, model::header_name_byte),
                Sent::Query => model::looks_like_a_key(t, 64, model::query_param_byte),
                Sent::Bearer => false,
            },
            _ => false,
        }
    }

    /// Judge the plain box `f`: a pasted command in the address box is emptied, text
    /// that looks like a key is moved to the Key box (emptied, undo history too, when the Key
    /// box already holds one). True when the box was emptied.
    fn judge(&mut self, f: Field) -> bool {
        let Some(t) = self.input(f).map(|i| i.text().to_string()) else { return false };
        let t = Zeroizing::new(t);
        if f == Field::Address && is_curl(t.trim()) {
            if let Some(i) = self.input_mut(f) {
                i.set_text("");
            }
            self.failure = Some(CURL_LATER.to_string());
            return true;
        }
        if !self.flagged(f) {
            return false;
        }
        if let Some(i) = self.input_mut(f) {
            i.set_text("");
        }
        if self.key.is_empty() {
            self.key.paste(t.trim());
            self.line = Some(KEY_MOVED.to_string());
        } else {
            self.line = Some(KEY_REMOVED.to_string());
        }
        true
    }

    /// After an edit of the plain box `f` that grew its text by `grew` bytes: text that arrives
    /// at once (a paste) is judged at once, typed text when the box is left or Save is pressed.
    fn after_edit(&mut self, f: Field, grew: usize) {
        self.failure = None;
        if grew >= PASTE_MIN {
            self.judge(f);
        }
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
                    Sent::Bearer => None,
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
        None
    }

    /// "Sent as" changed: the second box starts from the scheme's default.
    fn set_sent(&mut self, s: Sent) {
        if self.sent == s {
            return;
        }
        self.sent = s;
        let t = match s {
            Sent::Header => HEADER_DEFAULT,
            Sent::Query => PARAM_DEFAULT,
            _ => "",
        };
        self.extra.set_text(t);
        self.extra.placeholder = match s {
            Sent::Basic => "user".into(),
            _ => String::new(),
        };
        if s == Sent::Bearer && self.focus == Some(Field::Extra) {
            self.set_focus(Some(Field::Sent));
        }
        self.failure = None;
    }

    /// The template, its secret field's name, the plain values and the key to send.
    fn template(&mut self, reads: bool) -> Result<Built, String> {
        let extra = self.extra.text().trim().to_string();
        let auth = match self.sent {
            Sent::Bearer => Auth::Bearer { token: "token".into() },
            Sent::Basic => Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: false },
            Sent::Header => Auth::Header { header: extra.clone(), prefix: None, value: "value".into() },
            Sent::Query => Auth::Query { param: extra.clone(), value: "value".into() },
        };
        let t = model::quick_template(&self.final_name(), self.address.text().trim(), auth, reads)?;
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

/// What a save sends: the template, the key by its field's name, the plain values.
type Built = (model::Template, Vec<(String, SecretValue)>, BTreeMap<String, String>);

/// Text that arrives at once, at least this long, is judged at once.
const PASTE_MIN: usize = 8;

/// The address box holds text that is not a base address but looks like a key.
fn is_address_key(t: &str) -> bool {
    let lower = t.get(..8).unwrap_or(t).to_ascii_lowercase();
    !lower.starts_with("https://") && !lower.starts_with("http://") && !is_curl(t) && model::looks_like_a_key(t, 2048, |b| b.is_ascii_graphic())
}

/// A command line pasted for an address.
fn is_curl(t: &str) -> bool {
    let t = t.trim_start_matches(['$', '>', ' ']).to_ascii_lowercase();
    t == "curl" || t.starts_with("curl ") || t.starts_with("curl\t")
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

// -------------------------------------------------------------------- layout

#[derive(Clone, Debug)]
enum Piece {
    Title(String),
    Label(String),
    Hint(String),
    Error(String),
    Input(Field),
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
fn layout(q: &QuickForm, f: &Facts, snap: Option<&Snapshot>, m: &Metrics, width: f32) -> (Vec<Placed>, f32, f32) {
    let pad = m.px(8.0);
    let gap = m.px(6.0);
    let (lh, label_h, line_h) = (m.px(24.0), m.px(18.0), m.px(22.0));
    let w = (width - pad * 2.0).max(m.px(80.0));
    let chars = ((w / (m.ui_small * 0.55)).max(10.0)) as usize;
    let mut l = Lay { m, out: Vec::new(), y: 0.0, x0: pad, w, chars, footer: false };
    l.put(Rect::new(0.0, 0.0, width, m.px(22.0)), Piece::Title("Add key".into()), None);
    l.y = m.px(22.0) + gap;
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
    boxed(&mut l, Field::Name, "Name", name_hint, name_error);
    boxed(&mut l, Field::Address, "Address", Some(ADDRESS_HINT.into()), q.field_error(Field::Address, snap));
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
    let pr = Rect::new(pad, l.y, w.min(m.px(220.0)), lh);
    l.put(pr, Piece::Pick, Some((Rect::new(pad, l.y - label_h, w, lh + label_h), Field::Sent.hit())));
    l.y += lh + gap;
    if let Some(label) = q.sent.extra_label() {
        boxed(&mut l, Field::Extra, label, None, q.field_error(Field::Extra, snap));
    }
    // the folder box and the reads switch
    let cr = Rect::new(pad, l.y, w, line_h);
    l.put(cr, Piece::Check, Some((cr, Field::Folder.hit())));
    l.y += line_h;
    if !f.folder_usable() {
        l.lines(f.switch.reason(), false);
    }
    l.y += gap;
    let sr = Rect::new(pad, l.y, w, line_h);
    l.put(sr, Piece::Switch, Some((sr, Field::Reads.hit())));
    l.y += line_h;
    l.lines(READS_HINT, false);
    l.y += gap;
    // the footer: why Save is off, a refusal, the buttons
    let body_h = l.y;
    l.footer = true;
    l.y = m.px(4.0);
    if let Some(msg) = &q.failure {
        l.lines(msg, true);
        l.y += m.px(2.0);
    } else if let Some((_, why)) = q.problem(snap) {
        l.lines(&why, false);
        l.y += m.px(2.0);
    }
    let bh = m.px(26.0);
    // Advanced... is the longest word
    let room = w - gap * 2.0;
    let mut x = pad;
    for (b, share) in [(Field::Save, 0.26), (Field::Advanced, 0.44), (Field::Cancel, 0.30)] {
        let r = Rect::new(x, l.y, room * share, bh);
        l.put(r, Piece::Button(b), Some((r, b.hit())));
        x += room * share + gap;
    }
    l.y += bh + m.px(10.0);
    (l.out, body_h, l.y)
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
    let (_, body, footer) = layout(q, &f, wb.agent.custom.vault.snap.as_deref(), &wb.m, w);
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
    let (pieces, content_h, footer_h) = layout(q, &f, snap.as_deref(), &m, area.w);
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
    q.scroll = q.scroll.clamp(0.0, (content_h - body.h).max(0.0));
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
            Piece::Input(Field::Key) => {
                let Some(q) = form_mut(wb) else { continue };
                q.key.style = input_st;
                q.key.paint(scene, cx, r);
            }
            Piece::Input(fo) => {
                let Some(q) = form_mut(wb) else { continue };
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
                let (label, enabled) = match b {
                    Field::Save => (if saving { "Saving..." } else { "Save" }, !problem && !saving),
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
        let inside = q.body.contains(*pos)
            && match q.focus {
                Some(Field::Key) => q.key.rect().contains(*pos),
                Some(fo @ (Field::Name | Field::Address | Field::Extra)) => q.input(fo).is_some_and(|i| i.rect().contains(*pos)),
                _ => false,
            };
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
        (Field::Name | Field::Address | Field::Extra | Field::Key, _) if !saving => edit(wb, ev, cx),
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
            if let Some(q) = form_mut(wb).filter(|q| !q.saving) {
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
    let before = q.input(focus).map_or(0, |i| i.text().len());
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
            let grew = q.input(focus).map_or(0, |i| i.text().len()).saturating_sub(before);
            q.after_edit(focus, grew);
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
            if let Some(q) = form_mut(wb) {
                q.reads = !q.reads;
            }
        }
        Field::Save => save(wb, cx),
        Field::Advanced => advanced(wb, cx),
        Field::Cancel => cancel(wb, cx),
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
    let items: Vec<QuickItem> = [Sent::Bearer, Sent::Basic, Sent::Header, Sent::Query]
        .into_iter()
        .map(|s| QuickItem { label: s.label().to_string(), id: s.word().to_string(), detail: if s == q.sent { "current".into() } else { String::new() }, ..Default::default() })
        .collect();
    let pick = move |wb: &mut Workbench, cx: &mut Cx, it: &QuickItem| {
        let s = [Sent::Bearer, Sent::Basic, Sent::Header, Sent::Query].into_iter().find(|s| s.word() == it.id);
        if let (Some(q), Some(s)) = (form_mut(wb).filter(|q| q.id == id), s) {
            q.set_sent(s);
            // the second box is the next stop when there is one
            if s != Sent::Bearer {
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

/// Close the form: the key is wiped as the form drops.
pub fn close(wb: &mut Workbench) {
    if let Some(q) = st(wb).quick.as_mut() {
        q.key.wipe();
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
    for f in [Field::Name, Field::Address, Field::Extra] {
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
    q.saving = true;
    cx.request_redraw();
    send(wb, Command::QuickAdd { template, secrets, plain, folder, seen: None, test_first: false }, move |wb, cx, r| finished(wb, cx, id, &name, r));
}

/// The answer of `QuickAdd`.
fn finished(wb: &mut Workbench, cx: &mut Cx, id: u64, name: &str, r: Result<Outcome, Failure>) {
    let Some(q) = form_mut(wb).filter(|q| q.id == id) else { return };
    q.saving = false;
    match r {
        Ok(Outcome::NeedsReview { .. }) => {
            q.failure = Some(REVIEW_FIRST.to_string());
            wb.run_command(cx, "vault.confirmSettings", &json!({}));
        }
        Ok(_) => {
            close(wb);
            st(wb).tree.select_request = Some(format!("t:{name}"));
            wb.notify(Level::Info, &SAVED.replace("{name}", name));
        }
        Err(f) => {
            q.failure = Some(sentence(&f.message));
        }
    }
    cx.request_redraw();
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
    env.reads = if q.reads { Reads::Allow } else { Reads::Ask };
    t.draft.environments = vec![env];
    let extra = q.extra.text().trim().to_string();
    t.draft.auth = match q.sent {
        Sent::Bearer => Auth::Bearer { token: "token".into() },
        Sent::Basic => Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: false },
        Sent::Header if model::check_header_name(&extra).is_ok() => Auth::Header { header: extra, prefix: None, value: "value".into() },
        Sent::Header => Auth::Header { header: HEADER_DEFAULT.into(), prefix: None, value: "value".into() },
        Sent::Query if !extra.is_empty() && extra.bytes().all(model::query_param_byte) => Auth::Query { param: extra, value: "value".into() },
        Sent::Query => Auth::Query { param: PARAM_DEFAULT.into(), value: "value".into() },
    };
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
    let hides = |fo: Field| q.flagged(fo) || q.field_error(fo, snap).is_some_and(|e| e == model::KEY_SHAPED || e == model::ADDRESS_PATH_KEY);
    let shown = |fo: Field, t: &str| if hides(fo) { MASK.to_string() } else { t.to_string() };
    json!({
        "id": q.id,
        "focus": q.focus.map(Field::id),
        "name": {"value": shown(Field::Name, q.name.text()), "saved_as": shown(Field::Name, &q.final_name()), "error": q.field_error(Field::Name, snap), "rect": rect(Field::Name)},
        "address": {"value": shown(Field::Address, q.address.text()), "error": q.field_error(Field::Address, snap), "rect": rect(Field::Address)},
        "key": {"filled": !q.key.is_empty(), "rect": rect(Field::Key)},
        "sent": {"value": q.sent.word(), "label": q.sent.label(), "rect": rect(Field::Sent)},
        "extra": q.sent.extra_label().map(|l| json!({"label": l, "value": shown(Field::Extra, q.extra.text()), "error": q.field_error(Field::Extra, snap), "rect": rect(Field::Extra)})),
        "folder": {"checked": q.folder && f.folder_usable(), "enabled": f.folder_usable(), "reason": f.switch.reason(), "rect": rect(Field::Folder)},
        "reads": {"on": q.reads, "hint": READS_HINT, "rect": rect(Field::Reads)},
        "line": q.line,
        "failure": q.failure,
        "save": {"enabled": problem.is_none() && !q.saving, "why": problem.map(|(_, w)| w), "rect": rect(Field::Save)},
        "advanced": {"rect": rect(Field::Advanced)},
        "cancel": {"rect": rect(Field::Cancel)},
        "saving": q.saving,
    })
}
