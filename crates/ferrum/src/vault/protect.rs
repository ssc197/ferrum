//! The passphrase switch in the app: the status row that always says how the
//! vault unlocks, Require a Passphrase..., and Try Again for an old key the store kept; dumped
//! as `/vault/protect`.
//!
//! * Optional, never forced: nothing here runs unless the user picks the command (the palette, or
//!   the Vault view's "..." menu). A key-store vault gets no banner, notice or toast about the
//!   feature; the status row is a status, not a suggestion.
//! * The choice needs the user's own answers: a dialog whose default is Cancel, then the new
//!   passphrase typed twice into the secret prompt. No command argument answers either (the
//!   command reads none), and the passphrase goes from the prompt straight into the command.
//! * Shown only where a store is offered ([`super::VaultUi::store_offered`]) and the service that
//!   offered it is running (a switched-off Vault keeps the last value).

use super::unlock::{self, guest, vault};
use super::{fail, send, st};
use crate::menu::MenuEntry;
use crate::modal::Modal;
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_vault::keystore::Setup;
use ferrum_vault::service::{Command, FailureCode, VaultState};
use ferrum_vault::vault_file::KeyKind;
use serde_json::{Value, json};

/// The palette and menu title of `vault.requirePassphrase`.
pub const REQUIRE_TITLE: &str = "Require a Passphrase...";
/// The palette title of `vault.removeLeftoverKey`.
pub const REMOVE_TITLE: &str = "Remove Old Key from Keyring";
/// The Require a Passphrase dialog's question.
pub const ON_TITLE: &str = "Require a passphrase to unlock the vault?";
/// Its confirming button (Cancel is the default).
pub const CHOOSE: &str = "Choose Passphrase...";
/// The vault took the passphrase form (a first vault: it was made with one).
pub const ON_DONE: &str = "The vault now needs your passphrase.";
/// The switch landed but the file could not be read back: the next Unlock finishes it.
pub const ON_REOPEN: &str = "The vault now needs your passphrase. Unlock it to finish.";
/// The switch was sent and has not answered yet: the status row, and the command again.
pub const SWITCHING: &str = "The vault's protection is being changed.";
/// No vault, and no store answered at setup: Set Passphrase... makes it.
pub const NO_STORE_NOW: &str = "No system keyring answered; use Set Passphrase... to make the vault.";
/// A passphrase vault asked to require one.
pub const ALREADY: &str = "The vault already needs a passphrase.";
/// The command where no store is offered (macOS in v1, a run without a store).
pub const NOT_OFFERED: &str = "Changing how the vault is protected is not available on this system.";
/// The banner link of the old key's row: Try Again (`vault.removeLeftoverKey`).
pub const TRY_AGAIN_LINK: &str = "Try Again";

/// The store's name in the product's text: Windows' Credential Manager; elsewhere only the test
/// store reaches the switch.
pub fn store_name(windows: bool) -> &'static str {
    if windows { "Windows Credential Manager" } else { "the system keyring" }
}

/// The store of this build ([`store_name`]).
fn store() -> &'static str {
    store_name(cfg!(windows))
}

/// The Require a Passphrase dialog's detail: for an existing vault (`existing`), or for the first
/// vault, which is made with the passphrase instead of a key in the store.
pub fn on_detail(store: &str, existing: bool) -> String {
    let unlocked = "This does not protect the keys while the vault is unlocked: they are in Ferrum's memory, and a program running as you can read that memory or record what you type. Such a program can also replace the vault file with another one; the Vault view always shows how the vault unlocks.";
    let lost = "A lost passphrase cannot be recovered: the keys are gone and you start over. Letters, digits and spaces are safest.";
    if existing {
        format!(
            "Ferrum will ask for the passphrase the first time the vault is needed each time it runs, and after Lock. The vault's key is removed from {store}, so other programs running as you cannot open this vault while it is locked or Ferrum is closed. {unlocked} The old key may have been copied before now, and it still opens any older copy of vault.bin (a backup, a file history). If that matters, replace the API keys themselves afterwards. Settings confirmed before now are kept as they are; review each connection's address if that matters. {lost} Your saved keys are kept."
        )
    } else {
        format!(
            "Ferrum will create the vault protected by a passphrase instead of keeping its key in {store}. It will ask for the passphrase the first time the vault is needed each time it runs, and after Lock. {unlocked} {lost}"
        )
    }
}

/// Done, with the old key's store item deleted and read back absent.
pub fn on_removed(store: &str) -> String {
    format!("{ON_DONE} Its key was removed from {store}.")
}

/// Done, but the old key's store item is still there (`why`: the store's reason, never a value).
/// Also the banner row while it stays ([`banner_rows`]).
pub fn on_leftover(store: &str, why: &str) -> String {
    format!(
        "The vault now needs your passphrase, but its old key could not be removed from {store} ({why}). That key no longer opens the vault, but it opens any older copy of vault.bin. Remove the entry \"Ferrum Vault\" in {store}, or choose Try Again."
    )
}

/// Try Again deleted the old key's store item and read it back absent.
pub fn leftover_removed(store: &str) -> String {
    format!("The vault's old key was removed from {store}.")
}

/// Require a Passphrase on a vault whose key the store did not give.
pub fn no_key(store: &str) -> String {
    format!("The vault's key could not be read from {store}, so the vault cannot be changed now.")
}

/// The status row's sentence (and the status bar item's tooltip's): how the vault unlocks, from
/// the snapshot's form. None where no store is offered, and when the form is not known.
pub fn form_status(state: &VaultState, kind: Option<KeyKind>, store_offered: bool, store: &str) -> Option<String> {
    if !store_offered {
        return None;
    }
    match (state, kind) {
        (_, Some(KeyKind::Passphrase)) => Some("Unlocks with your passphrase.".into()),
        (_, Some(KeyKind::KeyStore)) => Some(format!("Key kept in {store}.")),
        (VaultState::None { setup: Setup::KeyStore }, None) => Some(format!("A new vault's key is kept in {store}.")),
        _ => None,
    }
}

/// The "..." menu's entries of the vault's form, by state: Require a
/// Passphrase... for a key-store vault or no vault where a store is offered; Change Passphrase...
/// for a passphrase vault; Lock for an open vault.
pub fn menu_entries(state: &VaultState, kind: Option<KeyKind>, store_offered: bool) -> Vec<MenuEntry> {
    let mut out = Vec::new();
    // (no store answered at setup: the no-keyring banner offers Set Passphrase... instead)
    let none = matches!(state, VaultState::None { setup: Setup::KeyStore });
    let failed = matches!(state, VaultState::Failed(_));
    if store_offered && !failed && (kind == Some(KeyKind::KeyStore) || (none && kind.is_none())) {
        out.push(MenuEntry::item(REQUIRE_TITLE, "vault.requirePassphrase"));
    }
    if !failed && kind == Some(KeyKind::Passphrase) {
        out.push(MenuEntry::item("Change Passphrase...", "vault.changePassphrase"));
    }
    if matches!(state, VaultState::Open) {
        out.push(MenuEntry::item("Lock", "vault.lock"));
    }
    out
}

/// A store is offered by the service that runs now (never the value a stopped one left).
fn offered(wb: &Workbench) -> bool {
    let c = &wb.agent.custom.vault;
    c.svc.is_some() && c.store_offered && wb.features.on(crate::features::Feature::Vault)
}

/// The status row's sentence for this window (None in a guest window).
pub fn status(wb: &Workbench) -> Option<String> {
    if guest(wb) {
        return None;
    }
    let s = wb.agent.custom.vault.snap.as_deref()?;
    if wb.agent.custom.vault.switching && offered(wb) {
        return Some(SWITCHING.into());
    }
    form_status(&s.vault, s.kind, offered(wb), store())
}

/// The old key's banner sentence while the open vault's last settle kept it.
pub fn leftover(wb: &Workbench) -> Option<String> {
    let s = wb.agent.custom.vault.snap.as_deref()?;
    let why = s.key_leftover.as_deref().filter(|_| matches!(s.vault, VaultState::Open))?;
    Some(on_leftover(store(), why))
}

/// The entries [`menu_entries`] gives this window.
pub fn entries(wb: &Workbench) -> Vec<MenuEntry> {
    match wb.agent.custom.vault.snap.as_deref() {
        // (nothing while the switch runs: the form is about to change)
        Some(_) if wb.agent.custom.vault.switching => Vec::new(),
        Some(s) if !guest(wb) => menu_entries(&s.vault, s.kind, offered(wb)),
        _ => Vec::new(),
    }
}

/// The palette lists Require a Passphrase... exactly where the menu offers it.
fn require_listed(wb: &Workbench) -> bool {
    entries(wb).iter().any(|e| matches!(e, MenuEntry::Item { command, .. } if command == "vault.requirePassphrase"))
}

/// The palette lists Remove Old Key from Keyring only while the store kept an old key.
fn remove_listed(wb: &Workbench) -> bool {
    !guest(wb) && leftover(wb).is_some()
}

/// A command's body (run only outside a guest window; it reads no argument).
type Action = fn(&mut Workbench, &mut Cx);

/// The commands of this file: id, title, body, when the palette lists it (never
/// where it would only say it cannot; still runnable by id).
#[allow(clippy::type_complexity)]
const COMMANDS: [(&str, &str, Action, fn(&Workbench) -> bool); 2] = [
    ("vault.requirePassphrase", REQUIRE_TITLE, |wb, cx| unlock::after_load(wb, cx, require_passphrase), require_listed),
    ("vault.removeLeftoverKey", REMOVE_TITLE, |wb, _| remove_leftover_key(wb), remove_listed),
];

/// What a command of this file says instead of running: in a guest window, every one of them
/// (the collaboration layer refuses `vault.*` there too; this is the commands' own check).
fn refusal(guest: bool, _id: &str) -> Option<&'static str> {
    guest.then_some(unlock::GUEST)
}

/// Register the commands (palette category "Vault"; a guest window refuses each).
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    for (id, title, f, listed) in COMMANDS {
        // the arguments are never read: no argument answers the dialog or a prompt
        wb.commands.register(
            Cmd::new(id, title, move |wb: &mut Workbench, cx: &mut Cx, _: &Value| match refusal(guest(wb), id) {
                Some(n) => wb.notify(Level::Info, n),
                None => f(wb, cx),
            })
            .category("Vault")
            .palette_when(listed),
        );
    }
}

/// Require a Passphrase...: a key-store vault, or no vault, where a store is offered.
fn require_passphrase(wb: &mut Workbench, _cx: &mut Cx) {
    if st(wb).switching {
        return wb.notify(Level::Info, SWITCHING);
    }
    let Some((state, kind)) = vault(wb) else { return };
    let existing = match (&state, kind) {
        (VaultState::Failed(why), _) => return wb.notify(Level::Error, &format!("The vault could not be opened: {why}")),
        (_, Some(KeyKind::Passphrase)) => return wb.notify(Level::Info, ALREADY),
        _ if !offered(wb) => return wb.notify(Level::Info, NOT_OFFERED),
        (_, Some(KeyKind::KeyStore)) => true,
        (VaultState::None { setup: Setup::KeyStore }, None) => false,
        (VaultState::None { .. }, _) => return wb.notify(Level::Info, NO_STORE_NOW),
        _ => return,
    };
    let detail = on_detail(store(), existing);
    let m = Modal::new(ON_TITLE, &detail, &[CHOOSE, "Cancel"], 1, move |wb, _, i| {
        if i != 0 {
            return;
        }
        unlock::ask_new_twice(wb, None, None, move |wb, new| {
            // the command the dialog described: the service refuses it if the vault changed since
            let c = if existing { Command::RequirePassphrase { new } } else { Command::SetPassphrase { new } };
            // (a second command meanwhile asks nothing; the status row says the change runs;
            // only for a command sent: `done` then always runs, the service's end included)
            if send(wb, c, move |wb, _, r| done(wb, existing, r)) != 0 {
                st(wb).switching = true;
            }
        });
    });
    super::show_modal(wb, m);
}

/// What the switch's answer says.
fn done(wb: &mut Workbench, existing: bool, r: Result<ferrum_vault::service::Outcome, ferrum_vault::service::Failure>) {
    st(wb).switching = false;
    match r {
        Ok(_) if !existing => wb.notify(Level::Info, ON_DONE),
        // the snapshot before this answer carries the settle's result (`key_leftover`)
        Ok(_) => match wb.agent.custom.vault.snap.as_deref().and_then(|s| s.key_leftover.clone()) {
            Some(why) => wb.notify(Level::Warning, &on_leftover(store(), &why)),
            None => wb.notify(Level::Info, &on_removed(store())),
        },
        Err(f) if f.code == FailureCode::Reopen => wb.notify(Level::Warning, ON_REOPEN),
        Err(f) if f.code == FailureCode::NoKeyStore => {
            st(wb).error = Some(f.message.clone());
            wb.notify(Level::Error, &no_key(store()));
        }
        Err(f) => fail(wb, &f),
    }
}

/// Try Again: delete the old key's store item once more.
fn remove_leftover_key(wb: &mut Workbench) {
    let had = wb.agent.custom.vault.snap.as_deref().is_some_and(|s| s.key_leftover.is_some());
    send(wb, Command::RemoveLeftoverKey, move |wb, _, r| match r {
        Ok(_) if had => wb.notify(Level::Info, &leftover_removed(store())),
        Ok(_) => {}
        Err(f) => match wb.agent.custom.vault.snap.as_deref().and_then(|s| s.key_leftover.clone()) {
            Some(why) => wb.notify(Level::Warning, &on_leftover(store(), &why)),
            None => fail(wb, &f),
        },
    });
}

/// `/vault/protect`: the status row's sentence, the menu entries offered, whether the old key's
/// row shows. Never a passphrase, a key or the store's item.
pub fn dump(wb: &Workbench) -> Value {
    let offered: Vec<String> = entries(wb)
        .into_iter()
        .filter_map(|e| match e {
            MenuEntry::Item { label, .. } => Some(label),
            MenuEntry::Separator => None,
        })
        .collect();
    json!({ "status": status(wb), "offered": offered, "leftover": leftover(wb).is_some() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(e: &[MenuEntry]) -> Vec<&str> {
        e.iter()
            .filter_map(|e| match e {
                MenuEntry::Item { label, .. } => Some(label.as_str()),
                MenuEntry::Separator => None,
            })
            .collect()
    }

    /// The three sentences by form, and none where no store is offered or the form is unknown.
    #[test]
    fn the_status_sentence_follows_the_form() {
        let s = "Windows Credential Manager";
        let none = VaultState::None { setup: Setup::KeyStore };
        assert_eq!(form_status(&VaultState::Locked, Some(KeyKind::Passphrase), true, s).as_deref(), Some("Unlocks with your passphrase."));
        assert_eq!(form_status(&VaultState::Open, Some(KeyKind::Passphrase), true, s).as_deref(), Some("Unlocks with your passphrase."));
        assert_eq!(form_status(&VaultState::Locked, Some(KeyKind::KeyStore), true, s).as_deref(), Some("Key kept in Windows Credential Manager."));
        assert_eq!(form_status(&VaultState::Open, Some(KeyKind::KeyStore), true, s).as_deref(), Some("Key kept in Windows Credential Manager."));
        assert_eq!(form_status(&none, None, true, s).as_deref(), Some("A new vault's key is kept in Windows Credential Manager."));
        for (state, kind) in [(VaultState::Locked, Some(KeyKind::Passphrase)), (VaultState::Open, Some(KeyKind::KeyStore)), (none.clone(), None)] {
            assert_eq!(form_status(&state, kind, false, s), None, "not offered: {state:?}");
        }
        assert_eq!(form_status(&VaultState::None { setup: Setup::Passphrase { why: "no keyring".into() } }, None, true, s), None);
        assert_eq!(form_status(&VaultState::Failed("x".into()), None, true, s), None);
        assert_eq!(store_name(true), "Windows Credential Manager");
        assert_eq!(store_name(false), "the system keyring");
    }

    /// The entries by state: Require for a key-store vault or none where offered, Change
    /// Passphrase for a passphrase vault, Lock for an open one.
    #[test]
    fn the_menu_entries_by_state() {
        let none = VaultState::None { setup: Setup::KeyStore };
        assert_eq!(labels(&menu_entries(&none, None, true)), [REQUIRE_TITLE]);
        assert!(labels(&menu_entries(&none, None, false)).is_empty());
        assert_eq!(labels(&menu_entries(&VaultState::Locked, Some(KeyKind::KeyStore), true)), [REQUIRE_TITLE]);
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::KeyStore), true)), [REQUIRE_TITLE, "Lock"]);
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::KeyStore), false)), ["Lock"]);
        assert_eq!(labels(&menu_entries(&VaultState::Locked, Some(KeyKind::Passphrase), true)), ["Change Passphrase..."]);
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::Passphrase), false)), ["Change Passphrase...", "Lock"]);
        assert!(labels(&menu_entries(&VaultState::Failed("x".into()), Some(KeyKind::KeyStore), true)).is_empty());
        // no store answered at setup: the no-keyring banner offers Set Passphrase...
        assert!(labels(&menu_entries(&VaultState::None { setup: Setup::Passphrase { why: "no keyring".into() } }, None, true)).is_empty());
    }

    /// A guest window refuses every command of this file, and only a guest window
    /// the guest check on one command only; end to end the collaboration layer refuses `vault.*`
    /// first, so only this test sees the commands' own check).
    #[test]
    fn every_command_refuses_in_a_guest_window() {
        assert_eq!(COMMANDS.map(|c| c.0), ["vault.requirePassphrase", "vault.removeLeftoverKey"]);
        for (id, _, _, _) in COMMANDS {
            assert_eq!(refusal(true, id), Some(unlock::GUEST), "{id}");
            assert_eq!(refusal(false, id), None, "{id}");
        }
    }

    /// The texts name the store and hold no placeholder.
    #[test]
    fn the_texts_name_the_store() {
        let s = "Windows Credential Manager";
        assert!(on_detail(s, true).contains("removed from Windows Credential Manager"));
        assert!(on_detail(s, false).starts_with("Ferrum will create the vault protected by a passphrase instead of keeping its key in Windows Credential Manager."));
        assert_eq!(on_removed(s), "The vault now needs your passphrase. Its key was removed from Windows Credential Manager.");
        assert_eq!(no_key(s), "The vault's key could not be read from Windows Credential Manager, so the vault cannot be changed now.");
        assert!(on_leftover(s, "access denied").contains("(access denied)") && !on_leftover(s, "x").contains("was removed"));
    }
}
