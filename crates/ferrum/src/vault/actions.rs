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
use crate::modal::Modal;
use crate::notify::Level;
use crate::quick_input::QuickItem;
use crate::workbench::Workbench;
use ferrum_vault::model::{Instance, Reference, check_project_name, check_template_name};
use ferrum_vault::service::{Command, Failure, Outcome, Snapshot, VaultState};
use ferrum_gfx::Cx;
use serde_json::Value;

/// Why the folder switch can or cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchState {
    Enabled,
    Guest,
    /// Agents is off: nothing could use the connections the switch turns on.
    AgentsOff,
    NoFolder,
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
    switch_state_of(super::folder_key(wb).is_some(), wb.collab.guest.is_some() || wb.host.is_collab(), wb.agents_trusted(), wb.features.on(crate::features::Feature::Agents))
}

impl SwitchState {
    /// The reason a disabled switch gives (tooltip, details, notification); empty when enabled.
    pub fn reason(self) -> &'static str {
        match self {
            SwitchState::Enabled => "",
            SwitchState::Guest => "Agents run on the host.",
            SwitchState::AgentsOff => "Agents is turned off.",
            SwitchState::NoFolder => "Open a folder to turn connections on for it.",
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
            SwitchState::Restricted => "restricted",
        }
    }
}

/// `/vault/folder`: the folder's key, the templates turned on for it, and the switch's
/// state (`enabled`, `guest`, `noFolder`, `restricted`).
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
enum Removal {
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

fn confirmed(a: &Value) -> bool {
    a.get("confirmed").and_then(Value::as_bool).unwrap_or(false)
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
fn remove(wb: &mut Workbench, cx: &mut Cx, what: Removal) {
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
    if confirmed(a) {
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
            if let Err(e) = check_template_name(&to) {
                wb.notify(Level::Error, &sentence(&e.0));
                return;
            }
            with_existing_vault(wb, cx, move |wb, _| {
                send(wb, Command::RenameTemplate { from, seen: None, to }, shown);
            });
        });
    } else if let Some((template, from)) = key.strip_prefix("p:").and_then(|k| k.split_once('/')).map(|(t, p)| (t.to_string(), p.to_string())) {
        let initial = from.clone();
        super::prompt(wb, &format!("New name for the project '{template}/{from}'"), &initial, all(&initial), move |wb, cx, to| {
            let to = to.trim().to_string();
            if to == from {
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
        if let Err(e) = check_template_name(&to) {
            wb.notify(Level::Error, &sentence(&e.0));
            return;
        }
        send(wb, Command::DuplicateTemplate { from, seen: None, to }, shown);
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

/// Turn the template on or off for this folder (`on`: none toggles). The first turn-on in a
/// folder with no entry yet asks first, unless `confirmed`.
fn set_folder(wb: &mut Workbench, template: String, on: Option<bool>, confirmed: bool) {
    let Some(folder) = super::folder_key(wb) else { return };
    let Some(snap) = st(wb).snap.clone() else {
        super::ensure_started(wb);
        return;
    };
    let on = on.unwrap_or_else(|| !snap.folders.is_on(&folder, &template));
    let first = on && !confirmed && !snap.folders.0.contains_key(&folder);
    let send_it = move |wb: &mut Workbench, folder: String, template: String| {
        send(wb, Command::SetFolder { folder, template, seen: None, on }, shown);
    };
    if !first {
        send_it(wb, folder, template);
        return;
    }
    let n = snap.connections.instances_of(&template).count();
    let message = format!("Let agents in '{}' use {template}?", crate::agent_mode::nav::folder_name(&folder));
    let detail = format!(
        "An agent you run in this folder can then read from this service ({n} instances) through Ferrum and ask you to approve changes. It never gets the keys. Turn this on only in folders you trust."
    );
    let m = Modal::new(&message, &detail, &["Turn On", "Cancel"], 1, move |wb, _cx, c| {
        if c == 0 {
            send_it(wb, folder, template);
        }
    });
    super::show_modal(wb, m);
}

/// `vault.turnOnForFolder`: a template from `template` or the row `key` (else the
/// selected row, else a pick of the templates).
fn turn_on_for_folder(wb: &mut Workbench, a: &Value) {
    let state = switch_state(wb);
    if state != SwitchState::Enabled {
        wb.notify(Level::Info, state.reason());
        return;
    }
    let on = a.get("on").and_then(Value::as_bool);
    let confirmed = confirmed(a);
    let named = a.get("template").and_then(Value::as_str).map(str::to_string).or_else(|| key_arg(wb, a).and_then(|k| template_of(&k)));
    if let Some(t) = named {
        set_folder(wb, t, on, confirmed);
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
    super::pick(wb, "Turn on connections for this folder", items, move |wb, _cx, item| set_folder(wb, item.id.clone(), on, confirmed));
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
    wb.commands.register(Cmd::new("vault.turnOnForFolder", "Turn On for This Folder...", |wb, _cx, a| turn_on_for_folder(wb, a)).category("Vault"));
    wb.commands.register(Cmd::new("vault.copyReference", "Copy Connection Reference", copy_reference).hidden());
}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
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
        assert_eq!(SwitchState::NoFolder.reason(), "Open a folder to turn connections on for it.");
        assert_eq!(SwitchState::Restricted.reason(), "This folder is in Restricted Mode.");
    }
}
