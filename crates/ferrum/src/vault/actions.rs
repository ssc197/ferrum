//! Row actions (delete, remove keys, rename, duplicate, copy reference) and the per-folder
//! switch.
//!
//! * Every command takes `{"key": <row key>}` (`t:`, `p:`, `i:`); without one it acts on the
//!   selected row.
//! * Delete and Remove Keys ask first (a modal naming what goes, Cancel the default) unless
//!   `"confirmed": true`. An action that touches keys, or a rename while a vault exists,
//!   waits for the vault through [`super::unlock::with_vault`].
//! * A name is checked with the model's own `check_*` function before anything is sent;
//!   a refused one is shown with the model's message.

use super::{fail, send, st};
use crate::modal::{DetailRow, Modal, Summary, Tone};
use crate::notify::Level;
use crate::quick_input::QuickItem;
use crate::workbench::Workbench;
use ferrum_vault::model::{Connections, Instance, Reference, check_project_name, check_template_name, env_name_byte, key_in_name_box, looks_like_a_key, project_name_byte};
use ferrum_vault::seal::{self, Drift};
use ferrum_vault::service::{Command, Failure, FailureCode, Outcome, Snapshot, VaultState};
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

/// Why the folder switch can or cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchState {
    Enabled,
    Guest,
    /// Agents is off: nothing could use the connections the switch turns on.
    AgentsOff,
    NoFolder,
    /// A scratch folder of Agent Mode (a chat without a project): never a switch.
    Scratch,
    Restricted,
}

/// The switch's state: a guest window first, then Agents off, then no folder, then a folder that
/// is not trusted. (The switch is the one part of Vault that is about agents.)
pub fn switch_state_of(has_folder: bool, guest: bool, trusted: bool, agents: bool) -> SwitchState {
    if guest {
        SwitchState::Guest
    } else if !agents {
        SwitchState::AgentsOff
    } else if !has_folder {
        SwitchState::NoFolder
    } else if !trusted {
        SwitchState::Restricted
    } else {
        SwitchState::Enabled
    }
}

/// [`switch_state_of`] for this window.
pub fn switch_state(wb: &Workbench) -> SwitchState {
    match switch_state_of(super::folder_key(wb).is_some(), wb.collab.guest.is_some() || wb.host.is_collab(), wb.agents_trusted(), wb.features.on(crate::features::Feature::Agents)) {
        // a scratch folder (agents may run there, the Vault never): after no folder, before
        // Restricted Mode
        SwitchState::Enabled | SwitchState::Restricted if wb.trust.scratch => SwitchState::Scratch,
        s => s,
    }
}

impl SwitchState {
    /// The reason a disabled switch gives (tooltip, details, notification); empty when enabled.
    pub fn reason(self) -> &'static str {
        match self {
            SwitchState::Enabled => "",
            SwitchState::Guest => "Agents run on the host.",
            SwitchState::AgentsOff => "Agents is turned off.",
            SwitchState::NoFolder => "Open a folder to use keys in it.",
            SwitchState::Scratch => super::view::IN_SCRATCH_DETAILS,
            SwitchState::Restricted => "This folder is in Restricted Mode.",
        }
    }

    /// The word of `/vault/folder/switch`.
    fn word(self) -> &'static str {
        match self {
            SwitchState::Enabled => "enabled",
            SwitchState::Guest => "guest",
            SwitchState::AgentsOff => "agentsOff",
            SwitchState::NoFolder => "noFolder",
            SwitchState::Scratch => "scratch",
            SwitchState::Restricted => "restricted",
        }
    }
}

/// `/vault/folder`: the folder's key, the templates turned on for it, and the switch's
/// state (`enabled`, `guest`, `agentsOff`, `noFolder`, `scratch`, `restricted`).
pub fn dump_folder(wb: &Workbench) -> Value {
    let key = super::folder_key(wb);
    let on: Vec<String> = match (&key, wb.agent.custom.vault.snap.as_ref()) {
        (Some(k), Some(s)) => s.folders.0.get(k).map(|f| f.on.clone()).unwrap_or_default(),
        _ => Vec::new(),
    };
    serde_json::json!({"key": key, "on": on, "switch": switch_state(wb).word()})
}

/// The instances a row key names: every instance of a template (`t:`), of a project
/// (`p:`), or the one instance (`i:`; none when the environment has no instance yet).
pub fn refs_of(snap: &Snapshot, key: &str) -> Vec<Reference> {
    let c = &snap.connections;
    if let Some(t) = key.strip_prefix("t:") {
        c.instances_of(t).map(Instance::reference).collect()
    } else if let Some((t, p)) = key.strip_prefix("p:").and_then(|k| k.split_once('/')) {
        c.instances_of(t).filter(|i| i.project.as_deref() == Some(p)).map(Instance::reference).collect()
    } else if let Some(r) = key.strip_prefix("i:").and_then(|r| Reference::parse(r).ok()) {
        c.instance(&r).map(Instance::reference).into_iter().collect()
    } else {
        Vec::new()
    }
}

/// The question, its detail and what goes (Delete, Remove Keys); none: nothing to remove.
type Plan = Option<(String, String, Removal)>;

/// What a confirmed Delete or Remove Keys sends.
pub(super) enum Removal {
    Template(String),
    Instances(Vec<Reference>),
    Keys(Vec<Reference>),
}

/// The row key's name as the user reads it: `catalogs`, `catalogs/catalog`,
/// `catalogs/catalog/stage`.
fn name_of(key: &str) -> &str {
    key.get(2..).unwrap_or(key)
}

/// The key of the command's arguments, else the selected row.
fn key_arg(wb: &Workbench, a: &Value) -> Option<String> {
    a.get("key").and_then(Value::as_str).map(str::to_string).or_else(|| wb.agent.custom.vault.tree.selected.clone())
}

/// The question is answered by the arguments (scripted tests only: [`super::pre_confirmed`]).
fn confirmed(wb: &Workbench, a: &Value) -> bool {
    super::pre_confirmed(wb, a)
}

/// "its 150 instances and their keys" / "its instance and its keys" / "its 3 instances"
/// (`keys`: one of them has a key).
fn instances_and_keys(n: usize, keys: bool) -> String {
    match (n == 1, keys) {
        (true, true) => "its instance and its keys".into(),
        (true, false) => "its instance".into(),
        (false, true) => format!("its {n} instances and their keys"),
        (false, false) => format!("its {n} instances"),
    }
}

/// The question, its detail and what goes, for Delete on `key`.
fn delete_plan(snap: &Snapshot, key: &str) -> Plan {
    let refs = refs_of(snap, key);
    let name = name_of(key);
    let keys = refs.iter().any(|r| has_keys(snap, r));
    if let Some(t) = key.strip_prefix("t:") {
        snap.connections.template(t)?;
        let detail = if refs.is_empty() {
            "The template is deleted. This cannot be undone.".to_string()
        } else {
            format!("The template, {} are deleted. This cannot be undone.", instances_and_keys(refs.len(), keys))
        };
        return Some((format!("Delete {name}?"), detail, Removal::Template(t.to_string())));
    }
    if refs.is_empty() {
        return None;
    }
    let what = if key.starts_with("p:") {
        let w = instances_and_keys(refs.len(), keys);
        format!("The project's {}", w.strip_prefix("its ").unwrap_or(&w))
    } else if keys {
        "The instance and its keys".to_string()
    } else {
        "The instance".to_string()
    };
    let detail = format!("{what} {} deleted. This cannot be undone.", if refs.len() == 1 && !keys { "is" } else { "are" });
    Some((format!("Delete {name}?"), detail, Removal::Instances(refs)))
}

/// The question, its detail and what goes, for Remove Keys on `key`: only the instances
/// that have a key.
fn remove_keys_plan(snap: &Snapshot, key: &str) -> Plan {
    let refs: Vec<Reference> = refs_of(snap, key).into_iter().filter(|r| has_keys(snap, r)).collect();
    if refs.is_empty() {
        return None;
    }
    let n = refs.len();
    let detail = if n == 1 {
        "The keys are removed from the vault; the instance stays. This cannot be undone.".to_string()
    } else {
        format!("The keys of {n} instances are removed from the vault; the instances stay. This cannot be undone.")
    };
    Some((format!("Remove the keys of {}?", name_of(key)), detail, Removal::Keys(refs)))
}

fn has_keys(snap: &Snapshot, r: &Reference) -> bool {
    snap.connections.instance(r).is_some_and(|i| !i.fields_set.is_empty())
}

/// A command's answer: a failure is shown; success shows itself in the next snapshot.
fn shown(wb: &mut Workbench, _cx: &mut Cx, r: Result<Outcome, Failure>) {
    if let Err(f) = r {
        fail(wb, &f);
    }
}

/// Send what a confirmed removal sends; through the vault when a key goes with it.
pub(super) fn remove(wb: &mut Workbench, cx: &mut Cx, what: Removal) {
    let Some(snap) = st(wb).snap.clone() else { return };
    let keys = match &what {
        Removal::Template(t) => snap.connections.instances_of(t).any(|i| !i.fields_set.is_empty()),
        Removal::Instances(refs) | Removal::Keys(refs) => refs.iter().any(|r| has_keys(&snap, r)),
    };
    let go = move |wb: &mut Workbench, _cx: &mut Cx| match what {
        Removal::Template(name) => {
            send(wb, Command::DeleteTemplate { name }, shown);
        }
        // one command each: one json write, one vault write, all or nothing
        Removal::Instances(references) => {
            send(wb, Command::DeleteInstances { references }, shown);
        }
        Removal::Keys(references) => {
            send(wb, Command::RemoveKeysOf { references }, shown);
        }
    };
    if keys {
        super::unlock::with_vault(wb, cx, go);
    } else {
        go(wb, cx);
    }
}

/// Delete or Remove Keys: ask (unless confirmed), then [`remove`].
fn ask_and_remove(wb: &mut Workbench, cx: &mut Cx, a: &Value, button: &'static str, plan: fn(&Snapshot, &str) -> Plan, nothing: &str) {
    let Some(key) = key_arg(wb, a) else { return };
    let Some(snap) = st(wb).snap.clone() else {
        super::ensure_started(wb);
        return;
    };
    let Some((message, detail, what)) = plan(&snap, &key) else {
        wb.notify(Level::Info, &format!("{} {nothing}", name_of(&key)));
        return;
    };
    if confirmed(wb, a) {
        remove(wb, cx, what);
        return;
    }
    let m = Modal::new(&message, &detail, &[button, "Cancel"], 1, move |wb, cx, c| {
        if c == 0 {
            remove(wb, cx, what);
        }
    })
    .irreversible(0);
    super::show_modal(wb, m);
}

/// Run `then` now, or once the vault is open when one exists (a rename moves keys).
fn with_existing_vault(wb: &mut Workbench, cx: &mut Cx, then: impl FnOnce(&mut Workbench, &mut Cx) + 'static) {
    let none = st(wb).snap.as_deref().is_some_and(|s| matches!(s.vault, VaultState::None { .. }));
    if none {
        then(wb, cx);
    } else {
        super::unlock::with_vault(wb, cx, then);
    }
}

/// The model's message as a sentence: its first letter capitalised.
pub(super) fn sentence(m: &str) -> String {
    let mut c = m.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The whole of `s` selected in a prompt.
fn all(s: &str) -> Option<std::ops::Range<usize>> {
    Some(0..s.chars().count())
}

fn rename(wb: &mut Workbench, a: &Value) {
    let Some(key) = key_arg(wb, a) else { return };
    if let Some(from) = key.strip_prefix("t:").map(str::to_string) {
        let initial = from.clone();
        super::prompt(wb, &format!("New name for the template '{from}'"), &initial, all(&initial), move |wb, cx, to| {
            let to = to.trim().to_string();
            if to == from {
                return;
            }
            if looks_like_a_key(&to, 32, env_name_byte) {
                wb.notify(Level::Error, &key_in_name_box("the template's name", "orders"));
                return;
            }
            if let Err(e) = check_template_name(&to) {
                wb.notify(Level::Error, &sentence(&e.0));
                return;
            }
            with_existing_vault(wb, cx, move |wb, _| {
                let t = from.clone();
                send_reviewed(wb, Reviewed::new(&t, move |_, seen| Command::RenameTemplate { from: from.clone(), seen, to: to.clone() }, shown));
            });
        });
    } else if let Some((template, from)) = key.strip_prefix("p:").and_then(|k| k.split_once('/')).map(|(t, p)| (t.to_string(), p.to_string())) {
        let initial = from.clone();
        super::prompt(wb, &format!("New name for the project '{template}/{from}'"), &initial, all(&initial), move |wb, cx, to| {
            let to = to.trim().to_string();
            if to == from {
                return;
            }
            if looks_like_a_key(&to, 64, project_name_byte) {
                wb.notify(Level::Error, &key_in_name_box("the project's name", "catalog"));
                return;
            }
            if let Err(e) = check_project_name(&to) {
                wb.notify(Level::Error, &sentence(&e.0));
                return;
            }
            with_existing_vault(wb, cx, move |wb, _| {
                send(wb, Command::RenameProject { template, from, to }, shown);
            });
        });
    }
}

fn duplicate(wb: &mut Workbench, a: &Value) {
    let Some(from) = key_arg(wb, a).and_then(|k| k.strip_prefix("t:").map(str::to_string)) else { return };
    let initial = format!("{from}-copy");
    super::prompt(wb, &format!("Name of the copy of the template '{from}'"), &initial, all(&initial), move |wb, _cx, to| {
        let to = to.trim().to_string();
        if looks_like_a_key(&to, 32, env_name_byte) {
            wb.notify(Level::Error, &key_in_name_box("the template's name", "orders"));
            return;
        }
        if let Err(e) = check_template_name(&to) {
            wb.notify(Level::Error, &sentence(&e.0));
            return;
        }
        let t = from.clone();
        send_reviewed(wb, Reviewed::new(&t, move |_, seen| Command::DuplicateTemplate { from: from.clone(), seen, to: to.clone() }, shown));
    });
}

/// An environment row's reference (`catalogs/catalog/stage`) on the clipboard.
fn copy_reference(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some(r) = key_arg(wb, a).and_then(|k| k.strip_prefix("i:").and_then(|r| Reference::parse(r).ok())) else { return };
    cx.clipboard_set(r.to_string());
}

/// The template a row key belongs to (`t:`, `p:` and `i:` keys).
fn template_of(key: &str) -> Option<String> {
    if !super::view::is_row_key(key) {
        return None;
    }
    let rest = key.get(2..)?;
    Some(rest.split('/').next().unwrap_or(rest).to_string())
}

/// What a switch turned off while the vault is locked says (a notification, and a line under
/// the template until the vault opens): `folders.json` has it now, the sealed copy only at the
/// next unlock.
pub const OFF_UNTIL_CLOSE: &str = "Off until Ferrum closes. Unlock to make it permanent.";
/// The same for a vault whose key is in the system keyring (it has no Unlock step: it opens
/// at the next change that needs it).
pub const OFF_UNTIL_OPEN: &str = "Off until Ferrum closes. It becomes permanent when the vault next opens.";

/// The off-while-locked sentence for a vault of `kind`.
pub fn off_text(kind: Option<ferrum_vault::vault_file::KeyKind>) -> &'static str {
    if kind == Some(ferrum_vault::vault_file::KeyKind::KeyStore) { OFF_UNTIL_OPEN } else { OFF_UNTIL_CLOSE }
}

/// [`off_text`] for this window's vault.
pub fn off_text_now(wb: &Workbench) -> &'static str {
    off_text(wb.agent.custom.vault.snap.as_deref().and_then(|s| s.kind))
}

/// Turn the template on or off for this folder (`on`: none toggles).
///
/// * Off is never blocked. With the vault locked the copy follows at the next unlock, and
///   until then the switch says so ([`OFF_UNTIL_CLOSE`]).
/// * On needs the vault: a locked one is unlocked first, a missing one set up first (the
///   unlock or set-up step, then the rest). Then the first turn-on in a folder with no entry
///   yet asks (unless `confirmed`), then a template the copy does not hold shows its settings
///   ([`send_reviewed`]) before anything is written.
///
/// `ask`: a turn-on always asks (a command: a keybinding, the palette, a menu); false only for
/// the user's own click or Space on the view's switch, where a folder that already has a
/// switch turns on without the question.
fn set_folder(wb: &mut Workbench, cx: &mut Cx, template: String, on: Option<bool>, confirmed: bool, ask: bool) {
    let Some(folder) = super::folder_key(wb) else { return };
    let Some(snap) = st(wb).snap.clone() else {
        super::ensure_started(wb);
        return;
    };
    let on = on.unwrap_or_else(|| !snap.folders.is_on(&folder, &template));
    if !on {
        send(wb, Command::SetFolder { folder: folder.clone(), template: template.clone(), seen: None, on: false }, move |wb, _cx, r| match r {
            Ok(_) => {
                let locked = st(wb).snap.as_deref().is_some_and(|s| matches!(s.vault, VaultState::Locked));
                if locked {
                    st(wb).off_locked.insert((folder, template));
                    let t = off_text_now(wb);
                    wb.notify(Level::Info, t);
                }
            }
            Err(f) => fail(wb, &f),
        });
        return;
    }
    if matches!(snap.vault, VaultState::Open) {
        turn_on(wb, folder, template, confirmed, ask);
    } else {
        // the unlock (or set-up) step first; Escape there leaves the switch off
        super::unlock::with_vault(wb, cx, move |wb, _| turn_on(wb, folder, template, confirmed, ask));
    }
}

/// [`set_folder`]'s turn-on once the vault can be used.
fn turn_on(wb: &mut Workbench, folder: String, template: String, confirmed: bool, ask: bool) {
    let Some(snap) = st(wb).snap.clone() else { return };
    let send_it = move |wb: &mut Workbench, folder: String, template: String| {
        let t = template.clone();
        send_reviewed(wb, Reviewed::new(&t, move |_, seen| Command::SetFolder { folder: folder.clone(), template: template.clone(), seen, on: true }, shown));
    };
    if confirmed || (!ask && snap.folders.0.contains_key(&folder)) {
        send_it(wb, folder, template);
        return;
    }
    let secret = if snap.connections.instances_of(&template).count() > 1 { "keys" } else { "key" };
    let many = match snap.connections.instances_of(&template).count() {
        0 | 1 => String::new(),
        n => format!(" ({n} keys)"),
    };
    let message = format!("Let agents in '{}' use {template}?", crate::agent_mode::nav::folder_name(&folder));
    let detail = format!(
        "Agents you run in this folder can then use this service{many} through Ferrum. Changes need your approval. They never get the {secret}. Turn this on only in folders you trust."
    );
    let m = Modal::new(&message, &detail, &["Turn On", "Cancel"], 1, move |wb, _cx, c| {
        if c == 0 {
            send_it(wb, folder, template);
        }
    });
    super::show_modal(wb, m);
}

/// Was the switch of `template` for this folder turned off while the vault was locked (and
/// the vault has not opened since)?
pub fn off_until_close(wb: &Workbench, template: &str) -> bool {
    let open = wb.agent.custom.vault.snap.as_deref().is_some_and(|s| matches!(s.vault, VaultState::Open));
    !open && super::folder_key(wb).is_some_and(|f| wb.agent.custom.vault.off_locked.contains(&(f, template.to_string())))
}

// --- the review step and Review and confirm ---------------------------------------------------

pub use ferrum_vault::service::STALE_REVIEW;
use ferrum_vault::service::{NOTHING_CONFIRMED, UNLOCK_TO_CHANGE};
/// The end of Review and confirm's message: "12 settings changed outside Ferrum: 3 change
/// where keys are sent or what is allowed" ([`review_message`]).
pub const REVIEW_MESSAGE: &str = "changed outside Ferrum";
const REVIEW_FOOTER: &str = "Confirm makes the values in the files the ones agents and requests use.";
const REVIEW_ACCESS: &str = " A folder switch or grant is kept only when you tick it.";
/// The first use's footer.
pub const FIRST_USE_FOOTER: &str = "Agents and requests will use these settings:";
/// The line under an instance's row that has stored keys (they stay).
pub const HAS_KEYS: &str = "has saved keys";
/// The line under a row whose confirmation deletes stored keys.
pub const REMOVES_KEYS: &str = "its saved keys will be removed";
const NOTHING_TO_REVIEW: &str = "Nothing was changed outside Ferrum.";

/// A drift value as the list shows it: control, bidi and zero-width characters made visible
/// (`reveal_text`), never cut; a space the wrapped list would hide (leading, trailing or one
/// of several in a row) as `␣`, a line break or tab as `\n`, `\t`, and any other whitespace
/// as `\u{..}`.
pub fn shown_text(s: &str) -> String {
    let t = ferrum_agent::policy::reveal_text(s);
    let c: Vec<char> = t.chars().collect();
    let mut out = String::with_capacity(t.len());
    for (i, &ch) in c.iter().enumerate() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            ' ' if i == 0 || i + 1 == c.len() || c[i - 1] == ' ' || c[i + 1] == ' ' => out.push('\u{2423}'),
            ' ' => out.push(' '),
            // any other whitespace (no-break, ideographic, thin, ...) would split or vanish in
            // the wrapped list: written as its code; so is a character that draws a
            // bar or a block like the dialog's own mark
            ch if ch.is_whitespace() || draws_a_bar(ch) => out.push_str(&format!("\\u{{{:x}}}", ch as u32)),
            _ => out.push(ch),
        }
    }
    out
}

/// A character that draws a line or a block a reader could take for the dialog's mark: box
/// drawing, block elements and the vertical bars outside ASCII (the ASCII `|` is shown as it is:
/// values hold it, and no value reaches the list's gutter).
pub fn draws_a_bar(c: char) -> bool {
    matches!(c as u32,
        0x2500..=0x259F // box drawing, block elements
        | 0x1FB00..=0x1FBFF // symbols for legacy computing (more blocks and bars)
        | 0x23B8..=0x23B9 | 0x23D0 | 0x239C..=0x23AF // bracket and line pieces, vertical line extension
        | 0x2758..=0x275A // light, medium and heavy vertical bars
        | 0x2223..=0x2226 | 0x2016 // divides, parallel, double vertical line
        | 0x01C0 | 0x05C0 | 0x07CA | 0x16C1 | 0x2160 | 0x217C | 0x2D4F | 0xA4F2 // letters drawn as a bar
        | 0xFF5C | 0xFFE8 | 0xFE31 | 0xFE33 | 0xFE34 // fullwidth and vertical forms
    )
}

/// A row's box in the list, with the row's hash (what Confirm sends when it is ticked).
pub type Tick = (String, Rc<Cell<bool>>);
/// How a [`Reviewed`] command is built for a digest.
type Make = Box<dyn Fn(&mut Workbench, Option<String>) -> Command>;

/// The list's rows for `drift`: the rows that grant access first (each with its own box,
/// unticked, when `boxes`), then the changed ones, then the unconfirmed ones (each group in
/// the service's order). Each row is its field, then
/// `was → now`, then a line when its keys go. Returns the rows and each box with its row's
/// hash.
pub fn list_rows(drift: &[Drift], boxes: bool, answers: Answers) -> (Vec<DetailRow>, Vec<Tick>) {
    list_rows_in(drift, boxes, answers, None)
}

/// [`list_rows`] where a connection added outside Ferrum that is exactly a quick key (`conns`: the
/// files' model) is named ONCE: one head with where its key goes and how, then each answer line
/// of the rows it stands for, unchanged. A new connection
/// that is anything but a quick key (another field, a header, a limit, a label, a variable), a
/// grant, or a row that changes an entry the copy holds is listed row by row as before.
pub fn list_rows_in(drift: &[Drift], boxes: bool, answers: Answers, conns: Option<&Connections>) -> (Vec<DetailRow>, Vec<Tick>) {
    let mut order: Vec<&Drift> = drift.iter().collect();
    // By what a row changes, the most dangerous first (a stable sort: the
    // service's order inside a class); the rows with a box stay on top
    order.sort_by_key(|d| (!d.grants_access, danger(d), !d.changed));
    let groups = conns.map(|c| quick_groups(&order, c)).unwrap_or_default();
    let mut rows = Vec::new();
    let mut ticks = Vec::new();
    for (i, d) in order.iter().copied().enumerate() {
        if let Some(g) = groups.iter().find(|g| g.members.contains(&i)) {
            if g.members[0] == i {
                emit_group(g, &order, boxes, answers, &mut rows, &mut ticks);
            }
            continue;
        }
        let mut head = DetailRow::head(shown_text(&d.what), None);
        if boxes && d.grants_access {
            let b = Rc::new(Cell::new(false));
            ticks.push((d.hash.clone(), b.clone()));
            head = head.with_check(b);
        }
        rows.push(head);
        if answers == Answers::Confirm {
            rows.push(DetailRow::line(format!("{} \u{2192} {}", shown_text(&d.was), shown_text(&d.now)), Tone::Normal));
            // "→ on" is the file's value: Confirm never adopts it
            if row_kind(d) == RowKind::AgentMode {
                rows.push(DetailRow::answer(CONFIRM_TURNED_OFF, Tone::Normal));
            }
            if d.removes_keys {
                rows.push(DetailRow::line(REMOVES_KEYS, Tone::Warning));
            } else if d.has_keys {
                rows.push(DetailRow::line(HAS_KEYS, Tone::Muted));
            }
            continue;
        }
        // With Restore offered, no line true for one answer only is shown as a fact;
        // each answer's outcome is the dialog's own fixed line
        let kind = row_kind(d);
        let value = match &kind {
            RowKind::Summing => NOT_SHOWN_VALUE.to_string(),
            RowKind::MovedBase(t) => format!("a base URL of {t} changed in the files"),
            _ => format!("{} \u{2192} {}", shown_text(&d.was), shown_text(&d.now)),
        };
        rows.push(DetailRow::line(value, Tone::Normal));
        if d.has_keys && !d.removes_keys {
            rows.push(DetailRow::line(HAS_KEYS, Tone::Muted));
        }
        let (confirm, restore) = kind.answers(d);
        if answers == Answers::Both {
            rows.push(DetailRow::answer(confirm, if d.removes_keys && d.has_keys { Tone::Warning } else { Tone::Normal }));
        }
        rows.push(DetailRow::answer(restore, Tone::Normal));
    }
    (rows, ticks)
}

/// A connection added outside Ferrum that is a quick key, and the rows (indices into the sorted
/// list) it stands for: its template's and instance's rows, then its folder switch row.
struct QuickGroup {
    name: String,
    /// The summary line: where requests go, how the key is sent, whether reads ask.
    summary: String,
    /// The template's and instance's rows, in list order, then the switch row's.
    members: Vec<usize>,
    /// The switch row (also the last of `members`).
    switch: Option<usize>,
}

/// The quick keys among the new connections of `order`. A template qualifies only when it IS what
/// `model::quick_template` makes of its own name, address, auth and reads (so nothing else of it
/// is hidden behind the head), its instance has no label, address or variable of its own, and every
/// row of it is "not confirmed" (new): anything else is listed row by row.
fn quick_groups(order: &[&Drift], conns: &Connections) -> Vec<QuickGroup> {
    use ferrum_vault::model::{Auth, Reads, quick_template};
    let mut out = Vec::new();
    for t in &conns.templates {
        if !ferrum_vault::model::is_single(t) {
            continue;
        }
        let env = &t.environments[0];
        let Ok(made) = quick_template(&t.name, &t.base_url, t.auth.clone(), env.reads == Reads::Allow) else { continue };
        // (a key saved from a proposal is sealed at Save, so a NEW connection that
        // carries a mark was written outside; it is never grouped, so its "proposal mark" row is
        // listed with the others and no tidy line vouches for where it came from)
        if t.proposed.is_some() || made != *t {
            continue;
        }
        let (t_pre, i_pre) = (format!("{}: ", t.name), format!("{}/", t.name));
        let inst = conns.instances_of(&t.name).next();
        if conns.instances_of(&t.name).count() > 1 || inst.is_some_and(|i| i.label.is_some() || i.base_url.is_some() || !i.vars.is_empty() || i.plain.keys().any(|k| !t.plain_fields().contains(&k.as_str()))) {
            continue;
        }
        let mine: Vec<usize> = order.iter().enumerate().filter(|(_, d)| d.what.starts_with(&t_pre) || d.what.starts_with(&i_pre)).map(|(i, _)| i).collect();
        let new = |i: &usize| {
            let d = order[*i];
            !d.changed && d.was == seal::NOT_CONFIRMED && !d.removes_keys && !d.grants_access
        };
        if !mine.iter().any(|i| order[*i].what.starts_with(&t_pre)) || !mine.iter().all(new) {
            continue;
        }
        let end = format!(": {} switch", t.name);
        let switch = order.iter().position(|d| d.what.starts_with("folder \"") && d.what.ends_with(&end) && !d.changed);
        let sent = match &t.auth {
            Auth::Bearer { .. } => "bearer token".to_string(),
            Auth::Basic { password, username_is_secret: true, .. } if password.is_empty() => "Basic, the key as the user name".to_string(),
            Auth::Basic { username, .. } => match inst.and_then(|i| i.plain.get(username)) {
                Some(u) => format!("Basic, user name {}", shown_text(u)),
                None => "Basic".to_string(),
            },
            Auth::Header { header, .. } => format!("header {header}"),
            Auth::Query { param, .. } => format!("query parameter {param}"),
            Auth::None => "no key".to_string(),
        };
        let summary = format!("{} \u{b7} {} \u{b7} {}", shown_text(&t.base_url), sent, if env.reads == Reads::Allow { "reads without asking" } else { "reads ask first" });
        let mut members = mine;
        if let Some(s) = switch {
            members.push(s);
        }
        members.sort_unstable();
        out.push(QuickGroup { name: t.name.clone(), summary, members, switch });
    }
    out
}

/// One quick key's block: one head naming it, its summary, then the answer lines of the rows it
/// stands for (the template's, then the folder switch's) exactly as the rows would have said them.
fn emit_group(g: &QuickGroup, order: &[&Drift], boxes: bool, answers: Answers, rows: &mut Vec<DetailRow>, ticks: &mut Vec<Tick>) {
    let mut head = DetailRow::head(format!("New connection {}", g.name), None);
    if let Some(s) = g.switch.map(|i| order[i]).filter(|d| boxes && d.grants_access) {
        let b = Rc::new(Cell::new(false));
        ticks.push((s.hash.clone(), b.clone()));
        head = head.with_check(b);
    }
    rows.push(head);
    rows.push(DetailRow::line(g.summary.clone(), Tone::Normal));
    let tell = |d: &Drift, rows: &mut Vec<DetailRow>| {
        let (confirm, restore) = row_kind(d).answers(d);
        if answers == Answers::Both {
            rows.push(DetailRow::answer(confirm, Tone::Normal));
        }
        if answers != Answers::Confirm {
            rows.push(DetailRow::answer(restore, Tone::Normal));
        }
    };
    // the template's row, then the instance's: each says its own answers
    for pre in [format!("{}: ", g.name), format!("{}/", g.name)] {
        if let Some(d) = g.members.iter().filter(|i| Some(**i) != g.switch).map(|i| order[*i]).find(|d| d.what.starts_with(&pre)) {
            tell(d, rows);
        }
    }
    if let Some(d) = g.switch.map(|i| order[i]) {
        let place = d.what.strip_suffix(&format!(": {} switch", g.name)).unwrap_or("a folder");
        rows.push(DetailRow::line(format!("{place}: agents in this folder {}", shown_text(&d.now)), Tone::Normal));
        tell(d, rows);
    }
}

/// Which answers a review list offers: its rows say what each one does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answers {
    /// Confirm only (a first use, a vault of before the sealed copy existed): the rows as the sealed copy shows them.
    Confirm,
    /// Restore only (the view's Restore link, or a file that cannot be read).
    Restore,
    /// Confirm · Restore · Cancel (Review and confirm).
    Both,
}

/// The value line of the row that sums up the rows past the list's bounds, when Restore is
/// offered (the row's own text says what Confirm does).
const NOT_SHOWN_VALUE: &str = "not shown in this list";

/// Which file a row of a file that cannot be read is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum File {
    Connections,
    Folders,
}

/// What a row is, for what each answer does to it. Decided from what the service alone writes
/// (its fixed field texts, values and flags, and names the copy holds, which are checked), so
/// a value the files hold never picks another row's sentence; anything else is a value.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RowKind {
    /// `<file> could not be read` (`seal::UNREADABLE_ROW`).
    Unreadable(File),
    /// `Vault in Agent Mode` (`seal::AGENT_MODE_ROW`): on in `connections.json`, off in the
    /// copy. Neither answer adopts it.
    AgentMode,
    /// `folders.json is missing` (`seal::MISSING_ROW`).
    Missing,
    /// `N more differences not shown`.
    Summing,
    /// An entry the copy does not hold (only in the files).
    FilesOnly,
    /// A switch, a grant or a folder entry only `folders.json` has (never adopted).
    AddedOutside,
    /// `<t>: folder switches`: a sealed base that moves at Confirm.
    MovedBase(String),
    /// A read grant of the copy that `folders.json` lacks.
    GrantMissing,
    /// An instance or a template the files lost (its keys go at Confirm).
    Removed,
    /// `<t>: CA file content`: the copy holds only its digest.
    CaContent,
    /// `<t>: OpenAPI document`: the copy holds the digest, not the document.
    OpenApi,
    /// Any other field of an entry the copy holds.
    Value,
}

/// `what` is `<t><suffix>` with `t` a template name the model accepts (no space, quote or
/// colon): its name, else None.
fn sealed_name<'a>(what: &'a str, suffix: &str) -> Option<&'a str> {
    what.strip_suffix(suffix).filter(|t| check_template_name(t).is_ok())
}

fn row_kind(d: &Drift) -> RowKind {
    use ferrum_vault::store::{CONNECTIONS_FILE, FOLDERS_FILE};
    // the service's fixed field text (no template, project or folder row has this name)
    if d.what == seal::AGENT_MODE_ROW {
        return RowKind::AgentMode;
    }
    if d.changed && d.what == format!("{CONNECTIONS_FILE} {}", seal::UNREADABLE_ROW) {
        return RowKind::Unreadable(File::Connections);
    }
    if d.changed && d.what == format!("{FOLDERS_FILE} {}", seal::UNREADABLE_ROW) {
        return RowKind::Unreadable(File::Folders);
    }
    if d.changed && d.what == format!("{FOLDERS_FILE} {}", seal::MISSING_ROW) {
        return RowKind::Missing;
    }
    if d.now == seal::NOT_SHOWN && d.what.strip_suffix(" more differences not shown").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return RowKind::Summing;
    }
    if !d.changed && d.was == seal::NOT_CONFIRMED {
        return RowKind::FilesOnly;
    }
    let folder_row = d.what.starts_with("folder \"") || d.what.starts_with("a folder entry ") || d.what.strip_suffix(" more folders").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if !d.changed && folder_row && [seal::ADDED_OUTSIDE, seal::GRANT_ADDED_OUTSIDE, seal::OUTSIDE_REMOVED].contains(&d.now.as_str()) {
        return RowKind::AddedOutside;
    }
    if d.changed
        && let Some(t) = sealed_name(&d.what, ": folder switches")
        && d.now == format!("switches for {t} will be turned off")
    {
        return RowKind::MovedBase(t.to_string());
    }
    if d.changed && d.what.starts_with("folder \"") && d.what.contains("\": read grant ") && d.was == "allow" && d.now == seal::NONE {
        return RowKind::GrantMissing;
    }
    if d.changed && d.removes_keys {
        return RowKind::Removed;
    }
    if d.changed && sealed_name(&d.what, ": CA file content").is_some() {
        return RowKind::CaContent;
    }
    if d.changed && sealed_name(&d.what, ": OpenAPI document").is_some() {
        return RowKind::OpenApi;
    }
    RowKind::Value
}

/// What Confirm does to a removed entry that has (or may have) saved keys.
pub const CONFIRM_REMOVES_KEYS: &str = "Confirm: removed, with its saved keys.";
pub const CONFIRM_REMOVED: &str = "Confirm: removed.";
pub const RESTORE_WRITTEN_BACK: &str = "Restore: written back.";
pub const CONFIRM_ADOPTED: &str = "Confirm: adopted.";
pub const RESTORE_REMOVED_FROM_FILES: &str = "Restore: removed from the files.";
pub const RESTORE_REMOVED: &str = "Restore: removed.";
pub const RESTORE_UNCHANGED: &str = "Restore: the switches stay as they are.";
pub const CONFIRM_NOT_SHOWN: &str = "Confirm: they stay unconfirmed, and their switches and grants are removed.";
pub const RESTORE_NOT_SHOWN: &str = "Restore: their confirmed values are written back, read grants included; a folder switch only where the files still have it on.";
pub const CONFIRM_CA: &str = "Confirm: the CA file as it is now is trusted.";
pub const RESTORE_CA: &str = "Restore: cannot bring this file back. Put the file back, or confirm it.";
pub const CONFIRM_OPENAPI: &str = "Confirm: the document with the new digest is used.";
pub const RESTORE_OPENAPI: &str = "Restore: the confirmed digest is written back. It cannot bring the document back: one that does not match is not used until it is attached again.";
pub const CONFIRM_UNREADABLE: &str = "Confirm: not offered while the file cannot be read.";
pub const RESTORE_UNREADABLE_CONNECTIONS: &str = "Restore: written again from the confirmed settings; limits, test results and OpenAPI dates and counts go back to their defaults.";
pub const RESTORE_UNREADABLE_FOLDERS: &str = "Restore: written again with no folder switch; the read grants are written back (each has its own row).";
pub const CONFIRM_MISSING: &str = "Confirm: every folder switch and read grant is removed.";
pub const RESTORE_MISSING: &str = "Restore: the read grants are written back (each has its own row); the folder switches stay off until you turn them on again.";
pub const CONFIRM_VALUE: &str = "Confirm: the value in the files (right of the arrow) is used.";
pub const RESTORE_VALUE: &str = "Restore: the confirmed value (left of the arrow) is written back.";
/// A value row whose confirmed side is `(none)`: the confirmed settings did not have it.
pub const RESTORE_VALUE_NEW: &str = "Restore: removed from the files (the confirmed settings do not have it).";
/// What each answer does to the Vault in Agent Mode row: both end with it off
/// (the row exists only while the file says on).
pub const CONFIRM_TURNED_OFF: &str = "Confirm: turned off.";
pub const RESTORE_TURNED_OFF: &str = "Restore: turned off.";

impl RowKind {
    /// The row's two fixed lines: what Confirm does, what Restore does.
    fn answers(&self, d: &Drift) -> (String, String) {
        let (c, r): (std::borrow::Cow<str>, &str) = match self {
            RowKind::Unreadable(File::Connections) => (CONFIRM_UNREADABLE.into(), RESTORE_UNREADABLE_CONNECTIONS),
            RowKind::Unreadable(File::Folders) => (CONFIRM_UNREADABLE.into(), RESTORE_UNREADABLE_FOLDERS),
            RowKind::AgentMode => (CONFIRM_TURNED_OFF.into(), RESTORE_TURNED_OFF),
            RowKind::Missing => (CONFIRM_MISSING.into(), RESTORE_MISSING),
            RowKind::Summing => (CONFIRM_NOT_SHOWN.into(), RESTORE_NOT_SHOWN),
            RowKind::FilesOnly => (CONFIRM_ADOPTED.into(), RESTORE_REMOVED_FROM_FILES),
            RowKind::AddedOutside => (CONFIRM_REMOVED.into(), RESTORE_REMOVED),
            // a moved base keeps no previous keys
            RowKind::MovedBase(t) => (format!("Confirm: switches for {t} turned off, and the previous keys of the connections it moves are forgotten.").into(), RESTORE_UNCHANGED),
            RowKind::GrantMissing => (CONFIRM_REMOVED.into(), RESTORE_WRITTEN_BACK),
            RowKind::Removed => (if d.has_keys { CONFIRM_REMOVES_KEYS } else { CONFIRM_REMOVED }.into(), RESTORE_WRITTEN_BACK),
            RowKind::CaContent => (CONFIRM_CA.into(), RESTORE_CA),
            RowKind::OpenApi => (CONFIRM_OPENAPI.into(), RESTORE_OPENAPI),
            RowKind::Value if d.was == seal::NONE => (CONFIRM_VALUE.into(), RESTORE_VALUE_NEW),
            RowKind::Value => (CONFIRM_VALUE.into(), RESTORE_VALUE),
        };
        (c.into_owned(), r.to_string())
    }

    /// Restore changes nothing for it (the copy holds only the file's digest).
    fn restore_cannot(&self) -> bool {
        *self == RowKind::CaContent
    }
}

/// The settings Restore would change: every row but those it cannot undo, the summing row
/// counted as the settings it sums up.
pub fn restorable(drift: &[Drift]) -> usize {
    drift
        .iter()
        .map(|d| match row_kind(d) {
            k if k.restore_cannot() => 0,
            RowKind::Summing => d.what.strip_suffix(" more differences not shown").and_then(|n| n.parse::<usize>().ok()).unwrap_or(1),
            _ => 1,
        })
        .sum()
}

/// The list holds a vault of before the sealed copy existed's first row: nothing is confirmed, Restore is not offered.
pub fn copyless(drift: &[Drift]) -> bool {
    drift.iter().any(|d| d.what == seal::CONFIRM_ONCE)
}

/// The rows of the files that cannot be read (Confirm cannot succeed while there is one).
fn unreadable(drift: &[Drift]) -> Vec<&Drift> {
    drift.iter().filter(|d| matches!(row_kind(d), RowKind::Unreadable(_))).collect()
}

/// A review row's class, the most dangerous first: 0 where keys go (a base
/// URL, auth and secret headers, a CA file, plain HTTP, the variables a base can hold, a row
/// past the list's bounds); 1 what is allowed (methods, read POSTs, protection, reads, headers,
/// the test request, projects and the rest not named here: an unknown member fails safe); 2
/// folder switches and read grants; 3 a whole entry added or removed (an instance,
/// the environments, a template); 4 cosmetic (description, notes, label).
pub fn danger(d: &Drift) -> u8 {
    if d.what.ends_with(" more differences not shown") {
        return 0;
    }
    // Vault in Agent Mode: it decides whether a whole kind of window gets the hub, by the service's fixed field text
    if row_kind(d) == RowKind::AgentMode {
        return 0;
    }
    // a file that cannot be read or is missing: first, as the service puts it
    if matches!(row_kind(d), RowKind::Unreadable(_) | RowKind::Missing) {
        return 0;
    }
    // the field: after the entry's name (`t: `, `t/p/e: `, `folder "<key>": `, whose `"` and
    // `\` are escaped)
    let field = match d.what.strip_prefix("folder \"") {
        Some(rest) => {
            let mut esc = false;
            let end = rest.char_indices().find(|(_, c)| {
                let quote = *c == '"' && !esc;
                esc = *c == '\\' && !esc;
                quote
            });
            end.map_or("", |(i, _)| rest[i + 1..].trim_start_matches(": "))
        }
        None => d.what.split_once(": ").map_or(d.what.as_str(), |(_, f)| f),
    };
    let is = |p: &str| field == p || field.starts_with(&format!("{p} "));
    if field.ends_with(" switch") || field.starts_with("read grant ") || field == "folder switches" {
        return 2;
    }
    if field == "instance" || field == "template" || field == "environments" {
        return 3;
    }
    if ["description", "notes", "label"].contains(&field) {
        return 4;
    }
    let keys_go = ["base URL", "auth", "secret headers", "CA file", "CA file content", "plain HTTP", "variable", "variables", "user name"].iter().any(|p| is(p))
        || (field.starts_with("environment ") && field.ends_with(" base URL"));
    if keys_go { 0 } else { 1 }
}

/// The message of a review list: how many rows, and how many change where keys are sent or
/// what is allowed (every class but the cosmetic one), counted by Ferrum.
pub fn review_counts(drift: &[Drift]) -> String {
    let n = drift.len();
    let k = drift.iter().filter(|d| danger(d) < 4).count();
    format!("{n} {} {}: {k} {} where keys are sent or what is allowed", if n == 1 { "setting" } else { "settings" }, REVIEW_MESSAGE, if k == 1 { "changes" } else { "change" })
}

/// The counts of a first use's review: "5 settings: 4 change where keys are sent or what is
/// allowed".
fn first_use_counts(drift: &[Drift]) -> String {
    let n = drift.len();
    let k = drift.iter().filter(|d| danger(d) < 4).count();
    format!("{n} {}: {k} {} where keys are sent or what is allowed", if n == 1 { "setting" } else { "settings" }, if k == 1 { "changes" } else { "change" })
}

/// The dialog of a list: its rows shown at once, Cancel the default and Enter's, the first
/// button dangerous, irreversible when keys go, and disabled (no focus, no answer) until the
/// list was shown to its end (then a click, or Tab and Enter, past its own guard).
fn list_modal(message: &str, footer: &str, first: &str, rows: Vec<DetailRow>, removes: bool, then: impl FnOnce(&mut Workbench, &mut Cx, usize) + 'static) -> Modal {
    let mut s = Summary::new(Vec::new(), footer, rows);
    s.expanded = true;
    let m = Modal::new(message, "", &[first, "Cancel"], 1, then).with_summary(s).after_reading();
    if removes { m.irreversible(0) } else { m }
}

/// Review and confirm: the snapshot's drift list as it is now, with both answers: Confirm sends the digest of exactly this list and the hashes of the ticked rows,
/// Restore the same digest; a list that changed since is refused by the service, said so, and
/// shown again from the new files (never sent again unseen). A vault of before the sealed copy existed has nothing
/// to restore (Confirm only); a file that cannot be read cannot be confirmed (Restore only).
fn open_review(wb: &mut Workbench) {
    open_list(wb, Origin::Review, None);
}

/// Which list a Restore answered: shown again from the same place when it is stale or failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// Review and confirm (Confirm · Restore · Cancel).
    Review,
    /// The view's Restore Confirmed Settings... link (Restore · Cancel).
    Restore,
}

/// The footer of a list that offers Restore. `kept`: the limits (but a key's calls per 24
/// hours, which are protected and have a row) and the rest are kept from `connections.json`
/// (false when it cannot be read).
fn restore_footer(kept: bool) -> String {
    let mut f = String::from("Restore writes the confirmed values (left of each arrow) back into the files and discards the rest. The files as they were are moved to the vault folder.");
    if kept {
        f.push_str(" Rate limits and timeouts, test results and OpenAPI dates and counts are not protected and stay as they are.");
    }
    f
}

/// The message of the Restore list: "Restore the confirmed settings? N settings changed outside
/// Ferrum will be discarded." (`n`: the rows Restore changes).
pub fn restore_message(n: usize) -> String {
    format!("Restore the confirmed settings? {n} {} {REVIEW_MESSAGE} will be discarded.", if n == 1 { "setting" } else { "settings" })
}

/// Said instead of a list of a vault of before the sealed copy existed with a file that cannot be read: neither
/// answer can succeed.
fn copyless_unreadable(rows: &[&Drift]) -> String {
    let what: Vec<String> = rows.iter().map(|d| format!("{}: {}", shown_text(&d.what), shown_text(&d.now))).collect();
    format!("{}. Nothing is confirmed yet, so nothing can be restored: fix or remove the file.", what.join("; "))
}

/// Restore says nothing it could change.
const NOTHING_TO_RESTORE: &str = "Restore cannot bring these files back. Put the files back, or confirm them.";

/// Show the list for `origin` from the snapshot as it is now. `error`: the sentence of the
/// Restore that just failed, shown in full above the list.
fn open_list(wb: &mut Workbench, origin: Origin, error: Option<String>) {
    let Some(snap) = st(wb).snap.clone() else {
        super::ensure_started(wb);
        return;
    };
    if snap.drift.is_empty() {
        if error.is_none() {
            wb.notify(Level::Info, NOTHING_TO_REVIEW);
        }
        return;
    }
    let drift = snap.drift.clone();
    let seen = seal::drift_digest(&drift);
    let bad = unreadable(&drift);
    let old = copyless(&drift);
    if old && !bad.is_empty() {
        wb.notify(Level::Warning, &copyless_unreadable(&bad));
        return;
    }
    // what can work: Confirm needs every file readable, Restore a copy and a row it changes
    let can_restore = !old && restorable(&drift) > 0;
    let can_confirm = bad.is_empty() && origin == Origin::Review;
    let answers = match (can_confirm, can_restore) {
        (true, true) => Answers::Both,
        (true, false) => Answers::Confirm,
        (false, true) => Answers::Restore,
        (false, false) => {
            wb.notify(Level::Info, if old { NOTHING_CONFIRMED } else { NOTHING_TO_RESTORE });
            return;
        }
    };
    let (rows, boxes) = list_rows_in(&drift, answers == Answers::Confirm, answers, Some(&snap.connections));
    let removes = drift.iter().any(|d| d.removes_keys);
    let mut s = Summary::new(error.into_iter().map(|e| (sentence(&e), Tone::Danger)).collect(), "", rows);
    s.expanded = true;
    let kept = !bad.iter().any(|d| row_kind(d) == RowKind::Unreadable(File::Connections));
    let m = match answers {
        Answers::Confirm => {
            s.footer = if boxes.is_empty() { REVIEW_FOOTER.to_string() } else { format!("{REVIEW_FOOTER}{REVIEW_ACCESS}") };
            let m = Modal::new(&review_counts(&drift), "", &["Confirm", "Cancel"], 1, move |wb, _cx, c| {
                if c == 0 {
                    let allow = boxes.iter().filter(|(_, b)| b.get()).map(|(h, _)| h.clone()).collect();
                    confirm(wb, allow, seen);
                }
            })
            .with_summary(s)
            .after_reading();
            if removes { m.irreversible(0) } else { m }
        }
        Answers::Both => {
            s.footer = format!("{REVIEW_FOOTER} {}", restore_footer(kept));
            s.answer_verb = "confirm or restore";
            // Cancel the default; Confirm and Restore each wait for the list and their own guard
            let m = Modal::new(&review_counts(&drift), "", &["Confirm", "Restore", "Cancel"], 2, move |wb, cx, c| match c {
                0 => confirm(wb, Vec::new(), seen),
                1 => restore(wb, cx, seen, origin, false),
                _ => {}
            })
            .with_summary(s)
            .after_reading_for(2);
            // Restore is never irreversible: the files are backed up first, or nothing is written
            if removes { m.irreversible(0) } else { m }
        }
        Answers::Restore => {
            s.footer = restore_footer(kept);
            s.answer_verb = "restore";
            Modal::new(&restore_message(restorable(&drift)), "", &["Restore", "Cancel"], 1, move |wb, cx, c| {
                if c == 0 {
                    restore(wb, cx, seen, origin, false);
                }
            })
            .with_summary(s)
            .after_reading()
        }
    };
    super::show_modal(wb, m);
}

/// The view's Restore list (Restore · Cancel).
fn open_restore(wb: &mut Workbench) {
    open_list(wb, Origin::Restore, None);
}

/// Send `ConfirmSettings`; a stale list is said and shown again.
fn confirm(wb: &mut Workbench, allow: Vec<String>, seen: String) {
    send(wb, Command::ConfirmSettings { allow, seen }, |wb, _cx, r| match r {
        Ok(_) => {}
        Err(f) if f.code == FailureCode::Invalid && f.message == STALE_REVIEW => {
            fail(wb, &f);
            open_review(wb);
        }
        Err(f) => fail(wb, &f),
    });
}

/// The keys of the notices of the last Restore (its result, the switches it left off, what it
/// moved aside, or its failure): a new Restore's replace them, never stack.
const RESTORE_KEYS: [&str; 5] = ["vault.restore.0", "vault.restore.1", "vault.restore.2", "vault.restore.3", "vault.restore.failed"];

/// A notice the service gives for a Restore that was written.
pub fn is_restore_notice(n: &str) -> bool {
    n.starts_with(ferrum_vault::service::RESTORED)
        || n.ends_with(" was missing or could not be read. Turn it on again in the Vault view.")
        || n.ends_with(" was missing or could not be read. Turn them on again in the Vault view.")
        || n.contains(" was not a regular file; it was moved to the ")
}

/// Show a Restore's notices as the service wrote them (from one snapshot), in place of the last
/// Restore's.
pub fn show_restore_notices(wb: &mut Workbench, notices: &[String]) {
    for k in RESTORE_KEYS {
        wb.toasts.dismiss_key(k);
    }
    for (k, n) in RESTORE_KEYS.iter().zip(notices) {
        log::info!("{n}");
        let level = if n == ferrum_vault::service::RESTORED { Level::Info } else { Level::Warning };
        wb.toasts.push_keyed(k, level, n, Vec::new(), false);
    }
}

/// Send `RestoreSettings` with the digest of the list shown. A stale list is said and shown
/// again; a locked vault runs the unlock step, then the same list's answer once more; a failure
/// is shown whole (it says which file was written, which was not, and where the old ones are),
/// in place of the last Restore's notices and above the list shown again.
fn restore(wb: &mut Workbench, _cx: &mut Cx, seen: String, origin: Origin, unlocked: bool) {
    let again = seen.clone();
    send(wb, Command::RestoreSettings { seen }, move |wb, cx, r| match r {
        // the notices come with the snapshot before this answer (`on_wake`)
        Ok(_) => {}
        Err(f) if f.code == FailureCode::Invalid && f.message == STALE_REVIEW => {
            fail(wb, &f);
            open_list(wb, origin, None);
        }
        Err(f) if f.code == FailureCode::VaultLocked && f.message == UNLOCK_TO_CHANGE && !unlocked => {
            super::unlock::with_vault(wb, cx, move |wb, cx| restore(wb, cx, again, origin, true));
        }
        Err(f) => {
            st(wb).error = Some(f.message.clone());
            for k in RESTORE_KEYS {
                wb.toasts.dismiss_key(k);
            }
            let said = sentence(&f.message);
            log::warn!("{said}");
            wb.toasts.push_keyed("vault.restore.failed", Level::Error, &said, Vec::new(), true);
            open_list(wb, origin, Some(f.message));
        }
    });
}

/// `vault.confirmSettings`: Review and confirm (through the unlock step).
fn confirm_settings(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    // Its arguments are ignored: a keybinding or any other caller can pass a digest anyone
    // computes from the files, so only the list the user sees is ever confirmed.
    let _ = a;
    super::unlock::with_vault(wb, cx, |wb, _| open_review(wb));
}

/// `vault.restoreSettings`: the Restore list (through the unlock step). Its arguments are
/// ignored, as Review and confirm's: a keybinding only opens the list.
fn restore_settings(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let _ = a;
    super::unlock::with_vault(wb, cx, |wb, _| open_restore(wb));
}

/// `vault.test.confirmed {"command": "vault.…", "args": {…}}` (scripted tests only): run the
/// command with [`super::pre_confirmed`] on, so its `confirmed` (or `path`) argument answers
/// its question.
fn test_confirmed(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some(id) = a.get("command").and_then(Value::as_str).filter(|i| i.starts_with("vault.")).map(str::to_string) else { return };
    let args = a.get("args").cloned().unwrap_or_else(|| json!({}));
    st(wb).test_confirmed = true;
    wb.run_command(cx, &id, &args);
    st(wb).test_confirmed = false;
}

/// `vault.test.confirmSettings {"seen", "allow"?}` (scripted tests only, never in a normal
/// run): answer a list the test read from the dump.
fn test_confirm_settings(wb: &mut Workbench, _cx: &mut Cx, a: &Value) {
    let Some(seen) = a.get("seen").and_then(Value::as_str) else { return };
    let allow = a.get("allow").and_then(Value::as_array).map(|v| v.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    confirm(wb, allow, seen.to_string());
}

/// The review step of a first use: the settings of `template` the copy does not hold yet, as
/// the files hold them. Continue runs `go` with the digest of this list (the command is sent
/// again with it); Cancel (the default, Escape) runs `cancel` and nothing is written.
/// `again`: this list answers a command already sent with a digest (the files changed again).
pub fn review_step(wb: &mut Workbench, template: &str, drift: &[Drift], digest: String, again: bool, go: impl FnOnce(&mut Workbench, &mut Cx, String) + 'static, cancel: impl FnOnce(&mut Workbench) + 'static) {
    if again {
        wb.notify(Level::Warning, STALE_REVIEW);
    }
    let (rows, _) = list_rows(drift, false, Answers::Confirm);
    let removes = drift.iter().any(|d| d.removes_keys);
    let m = list_modal(&format!("Confirm the settings of {}? {}", shown_text(template), first_use_counts(drift)), FIRST_USE_FOOTER, "Continue", rows, removes, move |wb, cx, c| {
        if c == 0 {
            go(wb, cx, digest);
        } else {
            cancel(wb);
        }
    });
    super::show_modal(wb, m);
}

/// A command that may answer `NeedsReview` (a save, a switch, a rename): how to build it with
/// a digest, what gets its other answers, what a cancelled review runs.
pub struct Reviewed {
    template: String,
    make: Make,
    then: super::Pending,
    cancel: Rc<dyn Fn(&mut Workbench)>,
    /// Runs first on every answer, a `NeedsReview` too (a counter of what is in flight).
    answer: Rc<dyn Fn(&mut Workbench)>,
    /// The unlock step ran once for it already (a second refusal is shown, not retried).
    unlocked: bool,
}

impl Reviewed {
    /// `make` builds the command for a digest (None the first time; it may count what it
    /// sends); `then` gets every answer but `NeedsReview`.
    pub fn new(template: &str, make: impl Fn(&mut Workbench, Option<String>) -> Command + 'static, then: impl FnOnce(&mut Workbench, &mut Cx, Result<Outcome, Failure>) + 'static) -> Reviewed {
        Reviewed { template: template.to_string(), make: Box::new(make), then: Box::new(then), cancel: Rc::new(|_| {}), answer: Rc::new(|_| {}), unlocked: false }
    }

    /// What runs first on every answer of a command sent.
    pub fn on_answer(mut self, f: impl Fn(&mut Workbench) + 'static) -> Reviewed {
        self.answer = Rc::new(f);
        self
    }

    /// What a cancelled review runs.
    pub fn on_cancel(mut self, f: impl Fn(&mut Workbench) + 'static) -> Reviewed {
        self.cancel = Rc::new(f);
        self
    }
}

/// Send `r`'s command; a `NeedsReview` shows the review step and Continue sends it again with
/// that list's digest (a second `NeedsReview` says the files changed again and shows the new
/// list). The command is never sent with a digest the user was not shown. Returns the id.
pub fn send_reviewed(wb: &mut Workbench, r: Reviewed) -> u64 {
    send_seen(wb, r, None)
}

fn send_seen(wb: &mut Workbench, mut r: Reviewed, seen: Option<String>) -> u64 {
    let again = seen.is_some();
    let c = (r.make)(wb, seen.clone());
    let answer = r.answer.clone();
    let id = send(wb, c, move |wb, cx, res| {
        (r.answer)(wb);
        match res {
            Ok(Outcome::NeedsReview { drift, digest }) => {
                let template = r.template.clone();
                let cancel = r.cancel.clone();
                review_step(wb, &template, &drift, digest, again, move |wb, _, d| {
                    send_seen(wb, r, Some(d));
                }, move |wb| cancel(wb));
            }
            // the copy cannot change while the vault is locked: the unlock step, then the
            // same command again (once)
            Err(f) if f.code == FailureCode::VaultLocked && f.message == UNLOCK_TO_CHANGE && !r.unlocked => {
                r.unlocked = true;
                let cancel = r.cancel.clone();
                super::unlock::with_vault_or(wb, cx, move |wb, _| {
                    send_seen(wb, r, seen);
                }, move |wb| cancel(wb));
            }
            other => (r.then)(wb, cx, other),
        }
    });
    if id == 0 {
        // refused before it was sent (Vault is off): no answer will uncount it
        answer(wb);
    }
    id
}

/// `vault.turnOnForFolder`: a template from `template` or the row `key` (else the
/// selected row, else a pick of the templates).
fn turn_on_for_folder(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    turn_on_for_folder_as(wb, cx, a, true);
}

/// The view's own switch (a click on it, or Space on its row): the user's gesture on Ferrum's
/// UI, which no keybinding can make. A folder that already has a switch turns on at once.
pub fn switch_clicked(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    turn_on_for_folder_as(wb, cx, a, false);
}

fn turn_on_for_folder_as(wb: &mut Workbench, cx: &mut Cx, a: &Value, ask: bool) {
    let state = switch_state(wb);
    if state != SwitchState::Enabled {
        wb.notify(Level::Info, state.reason());
        return;
    }
    let on = a.get("on").and_then(Value::as_bool);
    let confirmed = confirmed(wb, a);
    let named = a.get("template").and_then(Value::as_str).map(str::to_string).or_else(|| key_arg(wb, a).and_then(|k| template_of(&k)));
    if let Some(t) = named {
        set_folder(wb, cx, t, on, confirmed, ask);
        return;
    }
    let Some(snap) = st(wb).snap.clone() else {
        super::ensure_started(wb);
        return;
    };
    let folder = super::folder_key(wb).unwrap_or_default();
    let items: Vec<QuickItem> = snap
        .connections
        .templates
        .iter()
        .map(|t| QuickItem {
            label: t.name.clone(),
            description: if snap.folders.is_on(&folder, &t.name) { "on for this folder" } else { "off for this folder" }.into(),
            id: t.name.clone(),
            ..QuickItem::default()
        })
        .collect();
    super::pick(wb, "Turn on keys for this folder", items, move |wb, cx, item| set_folder(wb, cx, item.id.clone(), on, confirmed, ask));
}

// --- Vault in Agent Mode --------------------------------

/// The question before Vault in Agent Mode turns on.
pub const AGENT_MODE_QUESTION: &str = "Let Agent Mode chats use the Vault?";
/// The typed confirmation: the phrase, and the line that asks for
/// it, in the protected card's form ("Type <env> to allow").
pub const AGENT_MODE_PHRASE: &str = "agent mode";
pub const AGENT_MODE_PHRASE_LINE: &str = "Type agent mode to turn it on.";
const AGENT_MODE_DETAIL: &str = "Agent Mode chats in a trusted project folder can then use the keys that are on for that folder, as in the editor. Changes and protected reads still ask you on a card. Agents never get the keys. Chats without a project never use the Vault.";
/// Said when a turn-on was answered but the vault does not read it as on (an off it recorded
/// earlier waits for the next vault write: the row shows what agents get).
pub const AGENT_MODE_STILL_OFF: &str = "Vault in Agent Mode is still off.";

/// The row's own switch: a click on it, or Space on the row; either only opens the question. On:
/// turned off at once, nothing asked. Off: the unlock (or set-up) step, then the question (Cancel
/// the default; Turn On disabled until the user types "agent mode", then behind the guard of the
/// last character typed); no argument, command or key binding answers it. What the row shows is what the vault reads ([`super::hub::agent_mode_allowed`]),
/// never what was sent.
pub fn agent_mode_clicked(wb: &mut Workbench, cx: &mut Cx) {
    if super::hub::agent_mode_allowed(wb) {
        agent_mode_off(wb);
        return;
    }
    super::unlock::with_vault(wb, cx, |wb, _| ask_agent_mode(wb));
}

/// The question of [`agent_mode_clicked`] once the vault is open.
fn ask_agent_mode(wb: &mut Workbench) {
    // on already (the vault just opened says so): nothing to ask
    if super::hub::agent_mode_allowed(wb) {
        return;
    }
    // Turn On waits for the typed phrase and its own guard (a bound command and the
    // keys a user types while editing never answer it)
    let m = Modal::new(AGENT_MODE_QUESTION, AGENT_MODE_DETAIL, &["Turn On", "Cancel"], 1, |wb, _cx, c| {
        if c != 0 {
            return;
        }
        send(wb, Command::SetAgentMode { on: true }, |wb, _cx, r| match r {
            // the snapshot came before this answer: the row shows it as it is
            Ok(_) if !super::hub::agent_mode_allowed(wb) => wb.notify(Level::Warning, AGENT_MODE_STILL_OFF),
            Ok(_) => {}
            Err(f) => fail(wb, &f),
        });
    })
    .with_phrase(AGENT_MODE_PHRASE_LINE, AGENT_MODE_PHRASE);
    super::show_modal(wb, m);
}

/// Turn Vault in Agent Mode off: never refused, nothing asked (a locked vault takes it at its next
/// open; agents lose it at once).
fn agent_mode_off(wb: &mut Workbench) {
    send(wb, Command::SetAgentMode { on: false }, |wb, _cx, r| {
        if let Err(f) = r {
            fail(wb, &f);
        }
    });
}

/// `vault.setAgentMode`: `{"on": false}` turns it off. Anything else (an on, a "confirmed", no
/// argument) only shows the Vault view, whose top row holds the switch, and asks nothing: a
/// keybinding, which an agent can write, never raises the question.
fn set_agent_mode(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    if a.get("on").and_then(Value::as_bool) == Some(false) {
        agent_mode_off(wb);
        return;
    }
    super::show(wb, cx);
}

/// `/vault/agentMode`: what agents in Agent Mode get as this window judges it (`on`), the last
/// value an open vault gave in this run (`seen`, null before), and the row as last painted.
pub fn dump_agent_mode(wb: &Workbench) -> Value {
    let c = &wb.agent.custom.vault;
    let rj = |r: ferrum_gfx::Rect| json!([r.x, r.y, r.w, r.h]);
    let (row, switch, selected) = match c.agent_mode_painted {
        Some((r, s, sel)) => (rj(r), rj(s), sel),
        None => (Value::Null, Value::Null, false),
    };
    json!({"on": super::hub::agent_mode_allowed(wb), "seen": c.agent_mode_seen, "row": row, "switch": switch, "selected": selected})
}

/// Register this part's commands (row actions: hidden from the palette, they act on a row).
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(Cmd::new("vault.delete", "Delete Connection...", |wb, cx, a| {
        ask_and_remove(wb, cx, a, "Delete", delete_plan, "has nothing to delete.");
    }).hidden());
    wb.commands.register(Cmd::new("vault.removeKeys", "Remove Connection Keys...", |wb, cx, a| {
        ask_and_remove(wb, cx, a, "Remove Keys", remove_keys_plan, "has no keys.");
    }).hidden());
    wb.commands.register(Cmd::new("vault.rename", "Rename Connection...", |wb, _cx, a| rename(wb, a)).hidden());
    wb.commands.register(Cmd::new("vault.duplicateTemplate", "Duplicate Connection Template...", |wb, _cx, a| duplicate(wb, a)).hidden());
    wb.commands.register(Cmd::new("vault.turnOnForFolder", "Turn On for This Folder...", turn_on_for_folder).category("Vault"));
    wb.commands.register(Cmd::new("vault.copyReference", "Copy Connection Reference", copy_reference).hidden());
    // the row's link; never an external caller's
    wb.commands.register(Cmd::new("vault.confirmSettings", "Review and Confirm Connection Settings...", confirm_settings).hidden());
    // the row's second link; never an external caller's
    wb.commands.register(Cmd::new("vault.restoreSettings", "Restore Confirmed Connection Settings...", restore_settings).hidden());
    // turns Vault in Agent Mode off; never on
    wb.commands.register(Cmd::new("vault.setAgentMode", "Set Vault in Agent Mode", set_agent_mode).hidden());
    // scripted tests: run a vault command with its question answered by its arguments
    wb.commands.register(Cmd::new("vault.test.confirmed", "Test Run Vault Command Confirmed", test_confirmed).test_only());
    wb.commands.register(Cmd::new("vault.test.confirmSettings", "Test Confirm Connection Settings", test_confirm_settings).test_only());
}

/// This part's dump-state: the switches turned off while the vault was locked (`template`,
/// for this window's folder), when there are any.
pub fn dump(wb: &Workbench) -> Value {
    let Some(folder) = super::folder_key(wb) else { return Value::Null };
    let off: Vec<&String> = wb.agent.custom.vault.off_locked.iter().filter(|(f, _)| *f == folder).map(|(_, t)| t).filter(|t| off_until_close(wb, t)).collect();
    if off.is_empty() { Value::Null } else { json!({"offUntilClose": off}) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_state_table() {
        assert_eq!(switch_state_of(true, false, true, true), SwitchState::Enabled);
        assert_eq!(switch_state_of(true, true, true, true), SwitchState::Guest);
        assert_eq!(switch_state_of(false, false, true, true), SwitchState::NoFolder);
        assert_eq!(switch_state_of(true, false, false, true), SwitchState::Restricted);
        assert_eq!(switch_state_of(false, true, false, true), SwitchState::Guest, "guest first");
        assert_eq!(switch_state_of(false, false, false, true), SwitchState::NoFolder, "no folder before trust");
        assert_eq!(switch_state_of(true, false, true, false), SwitchState::AgentsOff);
        assert_eq!(switch_state_of(false, true, true, false), SwitchState::Guest, "guest before Agents off");
        assert_eq!(SwitchState::AgentsOff.reason(), "Agents is turned off.");
        assert_eq!(SwitchState::Enabled.reason(), "");
        assert_eq!(SwitchState::Guest.reason(), "Agents run on the host.");
        assert_eq!(SwitchState::NoFolder.reason(), "Open a folder to use keys in it.");
        assert_eq!(SwitchState::Restricted.reason(), "This folder is in Restricted Mode.");
    }

    fn row(what: &str, grants: bool, removes: bool) -> Drift {
        Drift { what: what.into(), was: "a".into(), now: "b".into(), hash: format!("h-{what}"), changed: true, grants_access: grants, has_keys: removes, removes_keys: removes }
    }

    /// The classes, and the counts the message states.
    #[test]
    fn review_rows_are_ordered_by_what_they_change_and_counted() {
        for (what, class) in [
            ("catalogs: base URL", 0),
            ("catalogs/catalog/stage: base URL", 0),
            ("catalogs: environment tst base URL", 0),
            ("catalogs: auth scheme", 0),
            ("catalogs: CA file content", 0),
            ("catalogs: plain HTTP", 0),
            ("catalogs/catalog/stage: variable region", 0),
            ("3 more differences not shown", 0),
            ("catalogs: methods 6", 1),
            ("catalogs: read POSTs /x", 1),
            ("catalogs: environment prod protected", 1),
            ("catalogs: environment stage reads", 1),
            ("catalogs: fixed headers X-Team", 1),
            ("catalogs: some member of a newer build", 1),
            ("folder \"/w\": catalogs switch", 2),
            ("folder \"/a\\\": base URL\": read grant catalogs/*/stage", 2),
            ("catalogs: folder switches", 2),
            ("catalogs/catalog/qa: instance", 3),
            ("catalogs: environments", 3),
            ("towns: template", 3),
            ("catalogs: description", 4),
            ("catalogs: notes", 4),
            ("catalogs/catalog/stage: label", 4),
        ] {
            assert_eq!(danger(&row(what, false, false)), class, "{what}");
        }
        let d = [row("a: description", false, false), row("a: base URL", false, false), row("b: notes", false, false)];
        assert_eq!(review_counts(&d), "3 settings changed outside Ferrum: 1 changes where keys are sent or what is allowed");
        assert_eq!(first_use_counts(&d[..1]), "1 setting: 0 change where keys are sent or what is allowed");
    }

    #[test]
    fn the_list_puts_access_rows_first_each_with_its_own_unticked_box() {
        let mut unconfirmed = row("new: base URL", false, false);
        unconfirmed.changed = false;
        let mut keyed = row("a/b/c: base URL", false, false);
        keyed.has_keys = true;
        let d = [unconfirmed, row("catalogs: base URL", false, false), row("folder \"/w\": catalogs switch", true, false), row("x/y/z: instance", false, true), row("folder \"/v\": catalogs switch", true, false), keyed];
        let (rows, boxes) = list_rows(&d, true, Answers::Confirm); // (the answers the list offers)
        let texts: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        let to = "a \u{2192} b";
        // After the access rows, by danger (base URLs before a removed instance)
        assert_eq!(texts, ["folder \"/w\": catalogs switch", to, "folder \"/v\": catalogs switch", to, "catalogs: base URL", to, "a/b/c: base URL", to, HAS_KEYS, "new: base URL", to, "x/y/z: instance", to, REMOVES_KEYS]);
        assert_eq!(boxes.iter().map(|(h, _)| h.as_str()).collect::<Vec<_>>(), ["h-folder \"/w\": catalogs switch", "h-folder \"/v\": catalogs switch"]);
        assert!(boxes.iter().all(|(_, b)| !b.get()), "unticked by default");
        assert_eq!(rows.iter().filter(|r| r.check.is_some()).count(), 2);
        // the first-use step has no boxes
        let (rows, boxes) = list_rows(&d, false, Answers::Confirm); // (the answers the list offers)
        assert!(boxes.is_empty() && rows.iter().all(|r| r.check.is_none()));
    }

    /// The rows painted only in a review of a large or broken vault (the
    /// summing row, a file that cannot be read, a missing folders.json) say each answer in the
    /// dialog's own lines; a value that imitates a service text is a value; Restore-only lists
    /// carry no Confirm line; the first-use list is as before.
    #[test]
    fn each_answer_is_said_by_the_dialog_for_every_row_kind() {
        let d = |what: &str, was: &str, now: &str, changed: bool| Drift { what: what.into(), was: was.into(), now: now.into(), hash: String::new(), changed, grants_access: false, has_keys: false, removes_keys: false };
        let answers = |x: &Drift, a: Answers| -> Vec<(String, bool)> { list_rows(std::slice::from_ref(x), false, a).0.into_iter().skip(1).map(|r| (r.text, r.answer)).collect() };
        let summing = d("123 more differences not shown", seal::NOT_CONFIRMED, seal::NOT_SHOWN, true);
        assert_eq!(answers(&summing, Answers::Both), [(NOT_SHOWN_VALUE.to_string(), false), (CONFIRM_NOT_SHOWN.into(), true), (RESTORE_NOT_SHOWN.into(), true)]);
        assert!(RESTORE_NOT_SHOWN.contains("read grants included"));
        let conns = d("connections.json could not be read", seal::NONE, "key must be a string", true);
        assert_eq!(answers(&conns, Answers::Restore), [("(none) \u{2192} key must be a string".to_string(), false), (RESTORE_UNREADABLE_CONNECTIONS.into(), true)]);
        let folders = d("folders.json could not be read", seal::NONE, "too big", true);
        assert_eq!(answers(&folders, Answers::Restore)[1], (RESTORE_UNREADABLE_FOLDERS.to_string(), true));
        let missing = d("folders.json is missing", "present", "1 folder switches and 1 read grants are off", true);
        assert_eq!(answers(&missing, Answers::Both)[1..], [(CONFIRM_MISSING.to_string(), true), (RESTORE_MISSING.to_string(), true)]);
        // first, like the service puts them
        assert_eq!((danger(&conns), danger(&missing)), (0, 0));
        // a value of the files that reads like a service text is a value
        let fake = d("catalogs: fixed headers x: folder switches", "a", "switches for catalogs will be turned off", true);
        assert_eq!(answers(&fake, Answers::Both)[1..], [(CONFIRM_VALUE.to_string(), true), (RESTORE_VALUE.to_string(), true)]);
        let fake = d("catalogs: fixed headers X", seal::NONE, seal::ADDED_OUTSIDE, true);
        assert_eq!(answers(&fake, Answers::Both)[1].0, CONFIRM_VALUE);
        let removed = Drift { removes_keys: true, has_keys: true, ..d("a/b/c: instance", "present", seal::NONE, true) };
        assert_eq!(answers(&removed, Answers::Both)[1..], [(CONFIRM_REMOVES_KEYS.to_string(), true), (RESTORE_WRITTEN_BACK.to_string(), true)]);
        assert!(!answers(&removed, Answers::Both).iter().any(|(t, _)| t == REMOVES_KEYS), "the Confirm-only line is not shown as a fact");
        assert_eq!(answers(&removed, Answers::Confirm), [("present \u{2192} (none)".to_string(), false), (REMOVES_KEYS.to_string(), false)]);
        // what Restore cannot change does not count
        assert_eq!(restorable(&[d("t: CA file content", "a", "b", true), d("t: notes", "a", "b", true)]), 1);
        assert!(copyless(&[d(seal::CONFIRM_ONCE, seal::NOT_CONFIRMED, seal::CONFIRM_ONCE_NOW, false)]));
    }

    /// Bars and blocks are escaped; a summing row
    /// counts the settings it sums up; a value the confirmed settings did not have says so; the
    /// moved base keeps its switches.
    #[test]
    fn bars_are_escaped_and_the_minor_sentences_are_true() {
        for c in ['\u{2502}', '\u{258e}', '\u{258f}', '\u{2588}', '\u{2500}', '\u{2759}', '\u{ff5c}', '\u{23d0}', '\u{01c0}', '\u{2223}', '\u{1fb70}'] {
            assert!(draws_a_bar(c), "{c:?}");
            assert_eq!(shown_text(&format!("a{c}b")), format!("a\\u{{{:x}}}b", c as u32), "{c:?}");
        }
        for c in ['|', 'l', 'I', '1', '/', '-', '\u{2192}'] {
            assert!(!draws_a_bar(c), "{c:?}");
        }
        let d = |what: &str, was: &str, now: &str| Drift { what: what.into(), was: was.into(), now: now.into(), hash: String::new(), changed: true, grants_access: false, has_keys: false, removes_keys: false };
        assert_eq!(restorable(&[d("1234 more differences not shown", seal::NOT_CONFIRMED, seal::NOT_SHOWN), d("t: notes", "a", "b"), d("t: CA file content", "a", "b")]), 1235);
        let rows = list_rows(&[d("t: fixed headers X", seal::NONE, "v")], false, Answers::Both).0;
        assert_eq!(rows.last().map(|r| r.text.as_str()), Some(RESTORE_VALUE_NEW));
        let rows = list_rows(&[d("t: folder switches", "on", "switches for t will be turned off")], false, Answers::Both).0;
        assert_eq!(rows.last().map(|r| r.text.as_str()), Some("Restore: the switches stay as they are."));
    }

    #[test]
    fn values_are_shown_whole_with_hidden_characters_made_visible() {
        let long = format!("https://h.example/{}", "p".repeat(5000));
        assert_eq!(shown_text(&long), long, "never cut");
        assert_eq!(shown_text("evil\u{202e}txt"), ferrum_agent::policy::reveal_text("evil\u{202e}txt"));
        assert_ne!(shown_text("evil\u{202e}txt"), "evil\u{202e}txt");
        assert_eq!(shown_text(" a  b c "), "\u{2423}a\u{2423}\u{2423}b c\u{2423}");
        assert_eq!(shown_text("a\nb\tc"), "a\\nb\\tc");
    }

    /// Whitespace other than a single inner space is never lost in the list
    /// (the wrapped list splits on every kind of whitespace).
    #[test]
    fn unicode_whitespace_is_shown_not_lost() {
        assert_eq!(shown_text("v1\u{3000}"), "v1\\u{3000}");
        assert_eq!(shown_text("a\u{a0}b"), "a\\u{a0}b");
        assert_eq!(shown_text("\u{2009}x"), "\\u{2009}x");
        assert_ne!(shown_text("v1\u{202f}"), shown_text("v1"));
        assert_eq!(shown_text("a b"), "a b", "a single inner space stays");
    }

    /// A key-store vault has no Unlock to point at.
    #[test]
    fn the_off_sentence_names_no_unlock_for_a_key_store_vault() {
        assert_eq!(off_text(Some(ferrum_vault::vault_file::KeyKind::Passphrase)), OFF_UNTIL_CLOSE);
        let k = off_text(Some(ferrum_vault::vault_file::KeyKind::KeyStore));
        assert!(!k.contains("Unlock") && k.starts_with("Off until Ferrum closes."), "{k}");
    }

    #[test]
    fn the_review_dialogs_default_to_cancel_and_say_when_keys_go() {
        let (rows, _) = list_rows(&[row("x", false, true)], true, Answers::Confirm); // (the answers the list offers)
        let m = list_modal(REVIEW_MESSAGE, REVIEW_FOOTER, "Confirm", rows, true, |_, _, _| {});
        assert_eq!(m.default, 1);
        assert!(m.is_dangerous(0) && m.is_irreversible(0));
        assert!(m.summary.as_ref().is_some_and(|s| s.expanded), "the list is shown at once");
        let m = list_modal(REVIEW_MESSAGE, REVIEW_FOOTER, "Confirm", Vec::new(), false, |_, _, _| {});
        assert_eq!(m.default, 1);
        assert!(m.is_dangerous(0) && !m.is_irreversible(0));
    }
}
