//! The card under the selected key: "Who may use this key in this folder?" with one switch
//! for Agents, one for Vault terminals and one for reads without asking. It is another way to
//! reach those settings, never a setting of its own: Agents is the menu's Turn On for This Folder,
//! Vault terminals is Allow in Vault Terminals, and reads is the key's own reads setting
//! (the form's "Reads" row). Each switch changes only its own setting, and anything that
//! widens what agents may do asks first.

use super::actions::{self, SwitchState};
use super::terminals;
use super::tree::{CKind, CRow, CState};
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_vault::model::{FolderState, Folders, Instance, Reads, Template, is_single};
use ferrum_vault::service::{Command, Snapshot, VaultState};
use serde_json::{Value, json};

pub const TITLE: &str = "Who may use this key in this folder?";
/// ... of a template with several environments or projects.
pub const TITLE_MANY: &str = "Who may use these keys in this folder?";
pub const AGENTS: &str = "Agents";
pub const TERMINALS: &str = "Vault terminals";
pub const READS: &str = "Reads without asking";

pub const AGENTS_ON: &str = "On for agent chats here.";
pub const AGENTS_OFF: &str = "Agent chats here cannot use it.";
pub const UNLOCK_TO_USE: &str = "Unlock the vault to use it.";
/// The folder cannot use keys for now (the reason is under the question).
pub const NOT_NOW: &str = "Not used here for now.";
pub const UNLOCK_TO_SEE: &str = "Unlock the vault to see.";
/// Said instead of the two above where a click opens the vault (its key is in the key store).
pub const CLICK_TO_UNLOCK: &str = "Click to unlock the vault. Nothing else changes.";
pub const TERMINALS_ON: &str = "Programs there, agents too, read without asking. No changes.";
pub const TERMINALS_OFF: &str = "Programs there cannot use it.";
pub const ONE_ENVIRONMENT_ONLY: &str = "Only for a key with one environment.";
pub const READS_ON: &str = "Agents read without asking, in every folder. Changes ask.";
pub const READS_OFF: &str = "Agents ask before reading. Changes always ask.";
pub const READS_FROM_CARD: &str = "Allowed here from a request card. It cannot be turned off here.";
pub const READS_SOME: &str = "Some reads run without asking.";
pub const READS_PROTECTED: &str = "Protected: reads always ask.";
pub const READS_CHANGED_OUTSIDE: &str = "Changed outside Ferrum. Review it first.";
pub const READS_PER_ENVIRONMENT: &str = "Set for each environment. Click to edit.";
/// Said beside reads that are allowed, of a key that counts some POST paths as reads.
pub const READS_POSTS_TOO: &str = "So do the POST paths it counts as reads.";
pub const PATH_RULES_TOO: &str = "Path rules can still ask or block.";

/// The question before reads are allowed.
pub const ALLOW_DETAIL: &str = "Agents that may use this key can then read from the service without asking you, and what they read goes to the model. This counts in every folder. Changes still ask.";
/// Added to the question of a key with `read_posts`.
pub const ALLOW_POSTS_TOO: &str = "The POST paths this key counts as reads will also run without asking.";

/// One of the card's three switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Agents,
    Terminals,
    Reads,
}

impl Choice {
    pub fn word(self) -> &'static str {
        match self {
            Choice::Agents => "agents",
            Choice::Terminals => "terminals",
            Choice::Reads => "reads",
        }
    }

    pub fn of(word: &str) -> Option<Choice> {
        [Choice::Agents, Choice::Terminals, Choice::Reads].into_iter().find(|c| c.word() == word)
    }

    fn label(self) -> &'static str {
        match self {
            Choice::Agents => AGENTS,
            Choice::Terminals => TERMINALS,
            Choice::Reads => READS,
        }
    }
}

/// What a switch shows. `Some` and `Unknown` draw a word, never a switch position that would
/// say more or less than is true.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    On,
    Off,
    Some,
    Unknown,
}

impl Shown {
    fn of(on: bool) -> Shown {
        if on { Shown::On } else { Shown::Off }
    }

    pub fn word(self) -> &'static str {
        match self {
            Shown::On => "on",
            Shown::Off => "off",
            Shown::Some => "some",
            Shown::Unknown => "locked",
        }
    }
}

struct Line {
    choice: Choice,
    shown: Shown,
    /// The switch answers a click (else it is drawn dimmed).
    enabled: bool,
    text: String,
}

/// What the reads setting of a key is in this folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadsState {
    /// Every environment's own setting allows them.
    Setting,
    /// Not the setting: a request card allowed them for all there is in this folder.
    Grant,
    Off,
    Some,
}

fn reads_state(snap: &Snapshot, folder: &str, t: &Template) -> ReadsState {
    let own = |e: &ferrum_vault::model::Environment| e.reads == Reads::Allow && !e.protected;
    if t.environments.iter().all(own) {
        return ReadsState::Setting;
    }
    let mut any = t.environments.iter().any(own);
    let mut covered = Vec::new();
    for (pattern, refs) in snap.covered.get(folder).into_iter().flatten() {
        if pattern.split('/').next() != Some(t.name.as_str()) {
            continue;
        }
        let mut one = Folders::default();
        one.0.insert(String::new(), FolderState { reads: [(pattern.clone(), Reads::Allow)].into(), ..Default::default() });
        covered.extend(snap.connections.instances_of(&t.name).map(Instance::reference).filter(|r| refs.contains(&r.to_string()) && one.read_grant("", r) == Some(Reads::Allow)));
    }
    any |= !covered.is_empty();
    // all of a single key: its one instance
    if is_single(t) && !covered.is_empty() && !t.environments[0].protected {
        return ReadsState::Grant;
    }
    if any { ReadsState::Some } else { ReadsState::Off }
}

/// Whether the files may say something else than the confirmed settings for `name`.
fn drifted(snap: &Snapshot, name: &str) -> bool {
    let (colon, slash) = (format!("{name}:"), format!("{name}/"));
    snap.drift.iter().any(|d| d.what.starts_with(&colon) || d.what.starts_with(&slash) || d.what.ends_with(" more differences not shown"))
}

/// The reads cannot be told from this snapshot: the vault is locked (the card grants are not
/// known then).
fn reads_unknown(snap: &Snapshot) -> bool {
    !matches!(snap.vault, VaultState::Open | VaultState::None { .. })
}

fn lines(wb: &Workbench, snap: &Snapshot, folder: &str, t: &Template) -> Vec<Line> {
    let folder_on = snap.folders.is_on(folder, &t.name);
    let folder_ok = actions::switch_state(wb) == SwitchState::Enabled;
    let locked = super::view::vault_locked(wb);
    let by_click = super::unlock::closed_key_store(wb);
    let to_use = if by_click { CLICK_TO_UNLOCK } else { UNLOCK_TO_USE };
    let to_see = if by_click { CLICK_TO_UNLOCK } else { UNLOCK_TO_SEE };
    let agents = Line {
        choice: Choice::Agents,
        shown: Shown::of(folder_on),
        enabled: folder_ok,
        text: if !folder_ok { NOT_NOW } else if locked { to_use } else if folder_on { AGENTS_ON } else { AGENTS_OFF }.to_string(),
    };

    let refused = terminals::why_not(wb);
    let single = is_single(t);
    let terminals = match (single, refused, terminals::is_on(wb, &t.name)) {
        (false, ..) => Line { choice: Choice::Terminals, shown: Shown::Off, enabled: false, text: ONE_ENVIRONMENT_ONLY.into() },
        (true, Some(why), _) => Line { choice: Choice::Terminals, shown: Shown::Off, enabled: false, text: if folder_ok { why } else { NOT_NOW }.into() },
        (true, None, None) => Line { choice: Choice::Terminals, shown: Shown::Unknown, enabled: true, text: to_see.into() },
        (true, None, Some(on)) => Line { choice: Choice::Terminals, shown: Shown::of(on), enabled: true, text: if on { TERMINALS_ON } else { TERMINALS_OFF }.into() },
    };

    let line = |shown, enabled, text: &str| Line { choice: Choice::Reads, shown, enabled, text: text.to_string() };
    let mut reads = if single && t.environments[0].protected {
        line(Shown::Off, false, READS_PROTECTED)
    } else if reads_unknown(snap) {
        line(Shown::Unknown, folder_ok, to_see)
    } else if drifted(snap, &t.name) {
        line(Shown::Unknown, false, READS_CHANGED_OUTSIDE)
    } else {
        match reads_state(snap, folder, t) {
            ReadsState::Setting => line(Shown::On, folder_ok, READS_ON),
            ReadsState::Grant => line(Shown::On, false, READS_FROM_CARD),
            ReadsState::Off => line(Shown::Off, folder_ok, READS_OFF),
            ReadsState::Some => line(Shown::Some, folder_ok, READS_SOME),
        }
    };
    if reads.shown != Shown::Unknown {
        if !single {
            reads.text = format!("{} {READS_PER_ENVIRONMENT}", reads.text);
        }
        if reads.shown != Shown::Off && !t.read_posts.is_empty() {
            reads.text = format!("{} {READS_POSTS_TOO}", reads.text);
        }
        if !t.path_rules.is_empty() {
            reads.text = format!("{} {PATH_RULES_TOO}", reads.text);
        }
    }
    vec![agents, terminals, reads]
}

/// The card's rows for the selected row `key` (a key's row only), its sentences wrapped to
/// `chars` characters. None for every other row.
pub fn rows(wb: &Workbench, key: &str, chars: usize) -> Vec<CRow> {
    let Some(name) = key.strip_prefix("t:") else { return Vec::new() };
    let Some(snap) = wb.agent.custom.vault.snap.as_deref() else { return Vec::new() };
    let Some(t) = snap.connections.template(name) else { return Vec::new() };
    let Some(folder) = super::folder_key(wb) else { return Vec::new() };
    let mut out = Vec::new();
    let mut n = 0;
    let mut next = |out: &mut Vec<CRow>, row: CRow| {
        for mut r in super::tree::wrapped(row, chars) {
            r.key = format!("{key}#card{n}");
            n += 1;
            out.push(r);
        }
    };
    let text = |kind, words: &str| {
        let mut r = CRow::new(kind, String::new(), 1, String::new());
        r.text = words.to_string();
        r
    };
    next(&mut out, text(CKind::CardTitle, if is_single(t) { TITLE } else { TITLE_MANY }));
    let state = actions::switch_state(wb);
    if state != SwitchState::Enabled {
        next(&mut out, text(CKind::CardText, state.reason()));
    }
    for l in lines(wb, snap, &folder, t) {
        let mut r = CRow::new(CKind::Choice, String::new(), 1, l.choice.label().to_string());
        r.on = match l.shown {
            Shown::On => Some(true),
            Shown::Off => Some(false),
            _ => None,
        };
        // a word instead of a switch; a locked vault's switch is drawn dimmed
        r.text = l.shown.word().to_string();
        r.state = if l.enabled { CState::None } else { CState::Locked };
        r.command = Some(("vault.card", json!({"template": name, "choice": l.choice.word()})));
        next(&mut out, r);
        next(&mut out, text(CKind::CardText, &l.text));
    }
    out
}

/// A click on one of the card's switches. On a key-store vault that is not open it only opens
/// it. Else turning something on goes the way the menu entry goes (and asks what it asks); a
/// switch that shows no plain on or off never changes anything by itself.
pub fn click(wb: &mut Workbench, cx: &mut Cx, name: &str, choice: Choice) {
    let key = format!("t:{name}");
    // what the card shows is not yet what is set: the next click acts on what is then on screen
    if super::unlock::closed_key_store(wb) && !super::unlock::guest(wb) {
        return super::unlock::open_key_store(wb, None);
    }
    let state = actions::switch_state(wb);
    match choice {
        // the menu entry's own way: turning on always asks
        Choice::Agents => {
            wb.run_command(cx, "vault.turnOnForFolder", &json!({"key": key}));
        }
        Choice::Terminals => {
            // None (locked): ask for "on", which opens the vault and then asks
            let on = terminals::is_on(wb, name) != Some(true);
            wb.run_command(cx, "vault.allowInTerminals", &json!({"key": key, "on": on}));
        }
        Choice::Reads if state != SwitchState::Enabled => wb.notify(Level::Info, state.reason()),
        Choice::Reads => reads_clicked(wb, cx, name.to_string()),
    }
}

fn template(wb: &Workbench, name: &str) -> Option<Template> {
    wb.agent.custom.vault.snap.as_deref()?.connections.template(name).cloned()
}

fn reads_clicked(wb: &mut Workbench, cx: &mut Cx, name: String) {
    let (Some(snap), Some(folder), Some(t)) = (wb.agent.custom.vault.snap.clone(), super::folder_key(wb), template(wb, &name)) else { return };
    // the form's own save asks for the CA file it shows, and several environments are
    // several settings: both are edited in the form
    if !is_single(&t) || t.ca_file.is_some() {
        wb.run_command(cx, "vault.edit", &json!({"key": format!("t:{name}")}));
        return;
    }
    if t.environments[0].protected {
        wb.notify(Level::Info, READS_PROTECTED);
    } else if reads_unknown(&snap) {
        // open it and show the state; the next click acts on what is then on screen
        super::unlock::with_vault(wb, cx, |_, _| {});
    } else if drifted(&snap, &name) {
        wb.notify(Level::Info, READS_CHANGED_OUTSIDE);
    } else {
        match reads_state(&snap, &folder, &t) {
            ReadsState::Grant => wb.notify(Level::Info, READS_FROM_CARD),
            ReadsState::Setting => save_reads(wb, cx, t, Reads::Ask),
            ReadsState::Off | ReadsState::Some => {
                let message = format!("Let agents read with {name} without asking?");
                let detail = if t.read_posts.is_empty() { ALLOW_DETAIL.to_string() } else { format!("{ALLOW_DETAIL} {ALLOW_POSTS_TOO}") };
                let m = crate::modal::Modal::new(&message, &detail, &["Allow", "Cancel"], 1, move |wb, cx, c| {
                    if c == 0 {
                        save_reads(wb, cx, t, Reads::Allow);
                    }
                });
                super::show_modal(wb, m);
            }
        }
    }
}

/// Save `old` with its one environment's reads as `reads`, as the form's Save would: refused
/// when the key changed since `old`, and reviewed first when it was never confirmed.
fn save_reads(wb: &mut Workbench, cx: &mut Cx, old: Template, reads: Reads) {
    let based_on = ferrum_vault::seal::template_digest(&old);
    let name = old.name.clone();
    let mut new = old;
    new.environments[0].reads = reads;
    super::unlock::with_vault(wb, cx, move |wb, _| {
        let t = name.clone();
        let make = move |_: &mut Workbench, seen| Command::SaveTemplate { template: new.clone(), based_on: Some(based_on.clone()), ca_seen: None, seen, replaces: Some(name.clone()) };
        actions::send_reviewed(wb, actions::Reviewed::new(&t, make, |wb, _, r| {
            if let Err(f) = r {
                super::fail(wb, &f);
            }
        }));
    });
}

/// `vault.test.card {"template", "choice"}`: a click on a card's switch (scripted tests).
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(
        Cmd::new("vault.test.card", "Test Click Key Card", |wb, cx, a| {
            let word = |k: &str| a.get(k).and_then(Value::as_str);
            if let (Some(name), Some(choice)) = (word("template"), word("choice").and_then(Choice::of)) {
                click(wb, cx, name, choice);
            }
        })
        .test_only(),
    );
}
