//! The passphrase switch in the app: the status row that always says how the
//! vault unlocks, Require a Passphrase..., Stop Requiring a Passphrase..., Try Again for an old
//! key the store kept, Use This Vault... for a passphrase vault replaced by one that needs none,
//! Unlock with Passphrase... for a change of protection that did not finish, and the texts of
//! Start Over's form; dumped as `/vault/protect`. Lock When Idle... for an open passphrase
//! vault: a menu at the view's "..." button (Never, 5 minutes, 15 minutes, 1 hour), the current
//! one checked; the service keeps the time and the deadline, the app arms one timer from it.
//!
//! * Optional, never forced: nothing here runs unless the user picks the command (the palette, or
//!   the Vault view's "..." menu). A key-store vault gets no banner, notice or toast about the
//!   feature; the status row is a status, not a suggestion. Where Windows Hello is offered
//!   it is the Protection row ([`protection_sentence`]) with one action under it
//!   ([`protection_action`]: Use Windows Hello, or Change... for a Windows Hello vault), and
//!   Settings' "Protect the Vault with" fronts the same switches ([`setting_value`],
//!   [`setting_command`]): it shows the file's form, is never saved, and a choice runs the
//!   command the menu runs. Nothing else shows them. Wherever the status row is shown it also
//!   carries the lock state ([`row`]): Lock on an open passphrase or Windows Hello vault,
//!   "Locked." with the Unlock actions on a locked one ([`locked_sentence`], [`lock_actions`]).
//! * The choice needs the user's own answers: a dialog whose default is Cancel, then the new
//!   passphrase typed twice into the secret prompt. No command argument answers either (the
//!   command reads none), and the passphrase goes from the prompt straight into the command.
//! * Shown only where a store is offered ([`super::VaultUi::store_offered`]) and the service that
//!   offered it is running (a switched-off Vault keeps the last value). The replaced vault and an
//!   unfinished change are shown wherever they arise: they are states of the file, not offers.
//! * Turning it off needs the dialog (Cancel the default, the other button behind a deliberate
//!   focus move) and the current passphrase typed into its own prompt, also when the vault is
//!   open. Use This Vault... is its dialog's button only. One switch at a time
//!   ([`super::VaultUi::switching`]).

use super::unlock::{self, Asking, guest, vault};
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

/// Start Over's note where the next vault is a passphrase vault: the locked vault's Lock When Idle
/// cannot be read, so the new vault starts at Never.
pub const LOCK_IDLE_NEVER: &str = "Lock When Idle is Never in the new vault.";
/// The palette and menu title of `vault.lockWhenIdle`.
pub const LOCK_IDLE_TITLE: &str = "Lock When Idle...";
/// Lock When Idle's choices, in its menu's order.
const IDLE_CHOICES: [(&str, Option<u32>); 4] = [("Never", None), ("5 minutes", Some(5)), ("15 minutes", Some(15)), ("1 hour", Some(60))];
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

// --- the texts of Stop Requiring, Use This Vault, recovery, Start Over ---------------

/// The menu and palette title of `vault.stopRequiringPassphrase`.
pub const STOP_TITLE: &str = "Stop Requiring a Passphrase...";
/// The off dialog's confirming button (Cancel is the default).
pub const STOP_BUTTON: &str = "Stop Requiring a Passphrase";
/// The off dialog's question.
pub const OFF_TITLE: &str = "Stop requiring a passphrase?";
/// The off prompt: its own, never Change Passphrase's (the typed secret is tied to what it
/// authorises).
pub const OFF_PROMPT: &str = "Vault passphrase, to stop requiring it";
/// Stop Requiring on a key-store vault.
pub const NOT_PASSPHRASE: &str = "The vault does not need a passphrase.";
/// The palette title of `vault.useKeyStoreVault`, and the replaced vault's banner link.
pub const USE_LINK: &str = "Use This Vault...";
/// The Use This Vault dialog's confirming button (Cancel is the default).
pub const USE_BUTTON: &str = "Use This Vault";
/// The Use This Vault dialog's question.
pub const USE_TITLE: &str = "Use a vault that does not need your passphrase?";
/// Use This Vault... while no replaced vault waits.
pub const NOTHING_REPLACED: &str = "No replaced vault is waiting to be used.";
/// The palette title of `vault.recoverWithPassphrase`, and the unfinished change's banner link.
pub const RECOVER_LINK: &str = "Unlock with Passphrase...";
/// The recovery prompt.
pub const RECOVER_PROMPT: &str = "Vault passphrase, to finish the change";
/// Recovery opened the vault.
pub const RECOVERED: &str = "The vault is open with your passphrase.";
/// Unlock with Passphrase... while nothing waits to be finished.
pub const NOTHING_TO_RECOVER: &str = "No unfinished change of the vault's protection is waiting to be finished.";
/// Start Over's first button when the form is unknown.
pub const START_OVER_WITH: &str = "Start Over with a Passphrase...";
/// Start Over's sentence for a passphrase vault: the next vault's form.
pub const NEXT_PASSPHRASE: &str = "The new vault will ask for a new passphrase.";
/// Start Over's sentence while a file of an unfinished change is beside the vault.
pub const UNFINISHED_KEPT: &str = "An unfinished change of protection is beside it: Unlock with Passphrase... may open it instead. Start Over moves that file aside too.";
/// Start Over's sentence for the replaced vault: the file there may be another window's vault.
pub const REPLACED_MOVED: &str = "The file there now is not the vault this window had: if another Ferrum window made it or turned its passphrase off, its keys are moved aside with it. Use This Vault... keeps it instead.";

/// Start Over's sentence for the replaced vault when the next vault's key may go to the store:
/// the other vault's store item is kept (the next vault gets an item of its own).
pub fn replaced_lost(store: &str) -> String {
    format!("The file there now is not the vault this window had: if another Ferrum window made it or turned its passphrase off, it is moved aside with its keys, and its key stays in {store}, so it can still be opened. Use This Vault... keeps it instead.")
}

/// `s` with its first letter in upper case (a store's name at the start of a sentence).
fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// The off dialog's detail: what is given up.
pub fn off_detail(store: &str) -> String {
    format!("The vault's key will be kept in {store}, which gives it to any program running as you without asking. Lock will then stop only Ferrum's agents and commands. Your saved keys are kept.")
}

/// The off is done.
pub fn off_done(store: &str) -> String {
    format!("The vault's key is now kept in {store}. The vault no longer asks for a passphrase.")
}

/// The off landed but the new file could not be read back: the next use opens it from the store.
pub fn off_reopen(store: &str) -> String {
    format!("The vault's key is now kept in {store}, but the new vault file could not be read back. Open the vault again to finish.")
}

/// A store item that is not this vault's refuses the off (`legacy`: the item of before the rename
/// to Vault).
pub fn foreign_item(store: &str, legacy: bool) -> String {
    let name = if legacy { "Ferrum Connections" } else { "Ferrum Vault" };
    format!(
        "{} already holds an entry \"{name}\" that is not this vault's. It may be the only key of a vault folder that was moved aside or of a kept vault.bin.damaged file. Remove it in {store} if no such folder or file is wanted, then try again.",
        cap(store)
    )
}

/// The store does not answer (or is not offered here): the vault keeps its passphrase.
pub fn no_store(store: &str) -> String {
    format!("{} did not answer; the vault keeps its passphrase.", cap(store))
}

/// The Use This Vault dialog's detail: what happened, both innocent causes, what is not in it.
pub fn use_detail(store: &str) -> String {
    format!(
        "This window's vault needed your passphrase. The file there now does not: its key is in {store}, where any program running as you can read it. Ferrum did not make this change in this window. If you used Start Over or turned the passphrase off in another Ferrum window, this is that vault. If you did neither, another program replaced the vault: do not enter keys into it. Unless the passphrase was turned off, the keys this window's vault held are not in this file, and using it moves nothing aside; Open Folder shows the vault's files."
    )
}

/// The notice when recovery took the kept file of an "off" (the service's own sentence).
pub fn recovered_from_kept() -> &'static str {
    ferrum_vault::service::RECOVERED_FROM_KEPT
}

/// Start Over's sentence for a key-store vault: the next vault's form.
pub fn next_key_store(store: &str) -> String {
    format!("The new vault's key is kept in {store}.")
}

/// Start Over's sentence when the form is unknown: both buttons say what they make.
pub fn next_unknown(store: &str) -> String {
    format!("How this vault was protected cannot be read. Start Over with a Passphrase... makes a new vault that asks for a new passphrase; Start Over makes one whose key is kept in {store}.")
}

/// The form Start Over gives the next vault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextForm {
    /// No store is offered: Start Over as before, nothing said of the form.
    Unchanged,
    /// The passphrase's: the header, the replaced vault, or this run's memory says passphrase.
    Passphrase,
    /// Unknown (a vault that does not open and whose header did not read): both are offered.
    Unknown,
    /// The store's.
    KeyStore,
}

/// [`NextForm`] from the snapshot: the passphrase form when the file's form (or this run's
/// memory, which `kind` carries) is the passphrase's or the vault was replaced
/// (`form_changed`); unknown for a failed vault of no known form; else the store's. Unchanged
/// where no store is offered.
pub fn next_form(state: &VaultState, kind: Option<KeyKind>, form_changed: bool, store_offered: bool) -> NextForm {
    if !store_offered {
        NextForm::Unchanged
    } else if form_changed || kind == Some(KeyKind::Passphrase) {
        NextForm::Passphrase
    } else if kind.is_none() && matches!(state, VaultState::Failed(_)) {
        NextForm::Unknown
    } else {
        NextForm::KeyStore
    }
}

/// The sentences Start Over's dialog adds to its detail, in order: the replaced vault's, the
/// unfinished change's, the next vault's form.
pub fn start_over_notes(form_changed: bool, recoverable: bool, next: NextForm) -> Vec<String> {
    let mut out = Vec::new();
    if form_changed {
        // the other vault stays openable either way: a passphrase vault next leaves the store's
        // items, and a key-store vault next gets an item of its own
        out.push(if next == NextForm::Passphrase { REPLACED_MOVED.to_string() } else { replaced_lost(store()) });
    }
    if recoverable {
        out.push(UNFINISHED_KEPT.to_string());
    }
    match next {
        NextForm::Passphrase => out.extend([NEXT_PASSPHRASE.to_string(), LOCK_IDLE_NEVER.to_string()]),
        NextForm::KeyStore => out.push(next_key_store(store())),
        NextForm::Unknown => out.push(next_unknown(store())),
        NextForm::Unchanged => {}
    }
    out
}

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
/// Passphrase... for a key-store vault or no vault where a store is offered; Stop Requiring a
/// Passphrase... (where a store is offered) and Change Passphrase... for a passphrase vault; Lock
/// When Idle... for an open passphrase vault; Lock for an open vault.
pub fn menu_entries(state: &VaultState, kind: Option<KeyKind>, store_offered: bool) -> Vec<MenuEntry> {
    let mut out = Vec::new();
    // (no store answered at setup: the no-keyring banner offers Set Passphrase... instead)
    let none = matches!(state, VaultState::None { setup: Setup::KeyStore });
    let failed = matches!(state, VaultState::Failed(_));
    if store_offered && !failed && (kind == Some(KeyKind::KeyStore) || (none && kind.is_none())) {
        out.push(MenuEntry::item(REQUIRE_TITLE, "vault.requirePassphrase"));
    }
    if store_offered && !failed && kind == Some(KeyKind::Passphrase) {
        out.push(MenuEntry::item(STOP_TITLE, "vault.stopRequiringPassphrase"));
    }
    if !failed && kind == Some(KeyKind::Passphrase) {
        out.push(MenuEntry::item("Change Passphrase...", "vault.changePassphrase"));
    }
    if matches!(state, VaultState::Open) && kind == Some(KeyKind::Passphrase) {
        out.push(MenuEntry::item(LOCK_IDLE_TITLE, "vault.lockWhenIdle"));
    }
    if matches!(state, VaultState::Open) {
        out.push(MenuEntry::item("Lock", "vault.lock"));
    }
    out
}

/// A store is offered by the service that runs now (never the value a stopped one left).
pub(super) fn offered(wb: &Workbench) -> bool {
    let c = &wb.agent.custom.vault;
    c.svc.is_some() && c.store_offered && wb.features.on(crate::features::Feature::Vault)
}

/// The status row's sentence for this window (None in a guest window). Where Windows Hello is
/// offered it is the Protection row ([`protection_sentence`]).
pub fn status(wb: &Workbench) -> Option<String> {
    if guest(wb) {
        return None;
    }
    let s = wb.agent.custom.vault.snap.as_deref()?;
    if super::hello::offered(wb) {
        // the wait for Windows Hello, then a switch that runs, then how the vault is protected
        if wb.agent.custom.vault.hello_waiting {
            return Some(super::hello::WAITING.into());
        }
        if wb.agent.custom.vault.switching {
            return Some(SWITCHING.into());
        }
        if let Some(t) = protection_sentence(s.kind, s.user_key_hardware, store()) {
            return Some(t);
        }
    }
    // Windows Hello: its own sentence (also where no store is offered), the wait for it first
    if let Some(t) = super::hello::status(wb) {
        return Some(t);
    }
    if wb.agent.custom.vault.switching && offered(wb) {
        return Some(SWITCHING.into());
    }
    form_status(&s.vault, s.kind, offered(wb), store())
}

// --- the Protection row and the Settings entry (where Windows Hello is offered) -----------

/// The Protection row's action on a key-store or passphrase vault (`vault.requireWindowsHello`).
pub const USE_HELLO_LINK: &str = "Use Windows Hello";
/// The Protection row's action on an open Windows Hello vault (`vault.changeProtection`).
pub const CHANGE_LINK: &str = "Change...";

/// The Protection row's sentence where Windows Hello is offered: how the vault's key is
/// protected, by form. None when the form is not known (no vault yet keeps [`form_status`]).
pub fn protection_sentence(kind: Option<KeyKind>, hardware: Option<ferrum_vault::user_key::Hardware>, store: &str) -> Option<String> {
    use ferrum_vault::user_key::Hardware;
    Some(match kind? {
        KeyKind::KeyStore => format!("Protection: {store}. Any program running as you can read the key."),
        KeyKind::Passphrase => "Protection: passphrase.".into(),
        KeyKind::UserKey => match hardware {
            Some(Hardware::Tpm) => "Protection: Windows Hello (TPM).".into(),
            Some(Hardware::Software) => format!("Protection: Windows Hello. {}", super::hello::SOFTWARE),
            _ => "Protection: Windows Hello.".into(),
        },
    })
}

/// The Protection row's one action (label, command): Use Windows Hello for a key-store or a
/// passphrase vault, Change... for an open Windows Hello vault; none where Windows Hello is not
/// offered (`hello_offered`), for a vault that does not open, and otherwise.
pub fn protection_action(state: &VaultState, kind: Option<KeyKind>, hello_offered: bool) -> Option<(&'static str, &'static str)> {
    if !hello_offered || matches!(state, VaultState::Failed(_)) {
        return None;
    }
    match kind? {
        KeyKind::KeyStore | KeyKind::Passphrase => Some((USE_HELLO_LINK, "vault.requireWindowsHello")),
        KeyKind::UserKey if matches!(state, VaultState::Open) => Some((CHANGE_LINK, super::hello::CHANGE_COMMAND)),
        KeyKind::UserKey => None,
    }
}

/// The Protection row's Lock (`vault.lock`) on an open vault that a Lock closes.
pub const LOCK_LINK: &str = "Lock";
/// The Protection row of a locked passphrase vault.
pub const LOCKED_PASSPHRASE: &str = "Locked. Unlocks with your passphrase.";
/// The Protection row of a locked Windows Hello vault.
pub const LOCKED_HELLO: &str = "Locked. Unlocks with Windows Hello.";
/// The tooltip of a key's switch while the vault is locked.
pub const LOCKED_SWITCH_TIP: &str = "The vault is locked. This setting is kept; nothing can use the key until you unlock.";

/// The Protection row's sentence while the vault is locked: a passphrase or a Windows Hello
/// vault (a key-store vault opens by itself: its row keeps its form's sentence). None otherwise.
pub fn locked_sentence(state: &VaultState, kind: Option<KeyKind>, hardware: Option<ferrum_vault::user_key::Hardware>) -> Option<String> {
    if !matches!(state, VaultState::Locked) {
        return None;
    }
    match kind? {
        KeyKind::Passphrase => Some(LOCKED_PASSPHRASE.into()),
        KeyKind::UserKey if hardware == Some(ferrum_vault::user_key::Hardware::Software) => Some(format!("{LOCKED_HELLO} {}", super::hello::SOFTWARE)),
        KeyKind::UserKey => Some(LOCKED_HELLO.into()),
        KeyKind::KeyStore => None,
    }
}

/// The Protection row's lock actions (label, command): Lock for an open passphrase or Windows
/// Hello vault; Unlock... for a locked passphrase vault; Unlock with Windows Hello and Unlock
/// with Recovery Key... for a locked Windows Hello vault. None for a key-store vault (it opens
/// by itself: Lock stays in the "..." menu) and for a vault that does not open.
pub fn lock_actions(state: &VaultState, kind: Option<KeyKind>) -> Vec<(&'static str, &'static str)> {
    match (state, kind) {
        (VaultState::Open, Some(KeyKind::Passphrase | KeyKind::UserKey)) => vec![(LOCK_LINK, "vault.lock")],
        (VaultState::Locked, Some(KeyKind::Passphrase)) => vec![(unlock::UNLOCK_LINK, "vault.unlock")],
        (VaultState::Locked, Some(KeyKind::UserKey)) => vec![(super::hello::UNLOCK_LINK, "vault.unlock"), (super::hello::RECOVERY_TITLE, "vault.unlockWithRecoveryKey")],
        _ => Vec::new(),
    }
}

/// The Protection row's actions, left to right: [`lock_actions`], then [`protection_action`].
pub fn row_actions(state: &VaultState, kind: Option<KeyKind>, hello_offered: bool) -> Vec<(&'static str, &'static str)> {
    let mut out = lock_actions(state, kind);
    out.extend(protection_action(state, kind, hello_offered));
    out
}

/// The Protection row of this window.
#[derive(Clone, Debug, PartialEq)]
pub struct ProtectionRow {
    pub text: String,
    /// The text says the vault is locked (the row draws the lock glyph).
    pub locked: bool,
    pub actions: Vec<(&'static str, &'static str)>,
}

/// This window's Protection row: where [`status`] gives a sentence, that sentence, or
/// [`locked_sentence`] while the vault is locked, with [`row_actions`] under it. While a switch
/// or Windows Hello runs it is the status alone; a vault replaced in another window keeps its
/// form's sentence (its banner says so and offers Unlock). None where there is no status row.
pub fn row(wb: &Workbench) -> Option<ProtectionRow> {
    let text = status(wb)?;
    let c = &wb.agent.custom.vault;
    let s = c.snap.as_deref()?;
    if c.switching || c.hello_waiting {
        return Some(ProtectionRow { text, locked: false, actions: Vec::new() });
    }
    if c.elsewhere {
        return Some(ProtectionRow { text, locked: false, actions: protection_action(&s.vault, s.kind, super::hello::offered(wb)).into_iter().collect() });
    }
    let actions = row_actions(&s.vault, s.kind, super::hello::offered(wb));
    Some(match locked_sentence(&s.vault, s.kind, s.user_key_hardware) {
        Some(text) => ProtectionRow { text, locked: true, actions },
        None => ProtectionRow { text, locked: false, actions },
    })
}

/// This window's Protection row action (none in a guest window, or while a switch or Windows
/// Hello runs).
pub fn action(wb: &Workbench) -> Option<(&'static str, &'static str)> {
    let c = &wb.agent.custom.vault;
    if guest(wb) || c.switching || c.hello_waiting {
        return None;
    }
    let s = c.snap.as_deref()?;
    protection_action(&s.vault, s.kind, super::hello::offered(wb))
}

/// The Settings entry "Protect the Vault with" (`ferrum.vault.protection`): its values.
pub const SETTING_STORE: &str = "credentialManager";
pub const SETTING_PASSPHRASE: &str = "passphrase";
pub const SETTING_HELLO: &str = "windowsHello";

/// The value the Settings entry shows: the vault's actual form (never a stored preference). None
/// when it is not known (no snapshot, a vault that does not open).
pub fn setting_value(state: &VaultState, kind: Option<KeyKind>) -> Option<&'static str> {
    match (state, kind) {
        (VaultState::Failed(_), _) => None,
        (_, Some(KeyKind::KeyStore)) | (VaultState::None { setup: Setup::KeyStore }, None) => Some(SETTING_STORE),
        (_, Some(KeyKind::Passphrase)) | (VaultState::None { setup: Setup::Passphrase { .. } }, None) => Some(SETTING_PASSPHRASE),
        (_, Some(KeyKind::UserKey)) => Some(SETTING_HELLO),
        _ => None,
    }
}

/// The Settings entry's choices: the store and a passphrase where a store is offered, a
/// passphrase and Windows Hello where Windows Hello is.
pub fn setting_choices(store_offered: bool, hello_offered: bool) -> Vec<&'static str> {
    let mut out = Vec::new();
    if store_offered {
        out.push(SETTING_STORE);
    }
    if store_offered || hello_offered {
        out.push(SETTING_PASSPHRASE);
    }
    if hello_offered {
        out.push(SETTING_HELLO);
    }
    out
}

/// The command a choice of the Settings entry runs: the same guided switch as the Vault view's
/// (its confirmation, prompts and recovery key). None for the vault's own form, and for a vault
/// that does not open.
pub fn setting_command(state: &VaultState, kind: Option<KeyKind>, chosen: &str) -> Option<&'static str> {
    if matches!(state, VaultState::Failed(_)) || setting_value(state, kind) == Some(chosen) {
        return None;
    }
    match (chosen, kind) {
        (SETTING_HELLO, _) => Some("vault.requireWindowsHello"),
        (SETTING_STORE | SETTING_PASSPHRASE, Some(KeyKind::UserKey)) => Some("vault.stopWindowsHello"),
        (SETTING_PASSPHRASE, Some(KeyKind::KeyStore) | None) => Some("vault.requirePassphrase"),
        (SETTING_STORE, Some(KeyKind::Passphrase)) => Some("vault.stopRequiringPassphrase"),
        _ => None,
    }
}

/// What this window offers: the running service's offers; before it runs, what a Windows build
/// offers (the store and Windows Hello), checked again once a choice starts it.
fn offers(wb: &Workbench) -> (bool, bool) {
    if wb.agent.custom.vault.svc.is_some() { (offered(wb), super::hello::offered(wb)) } else { (cfg!(windows), cfg!(windows)) }
}

/// The Settings entry is listed: the Vault is on, not a guest window, and there is a choice.
pub fn setting_listed(wb: &Workbench) -> bool {
    let (store, hello) = offers(wb);
    !guest(wb) && wb.features.on(crate::features::Feature::Vault) && setting_choices(store, hello).len() > 1
}

/// The Settings entry's choices in this window.
pub fn setting_choices_here(wb: &Workbench) -> Vec<&'static str> {
    let (store, hello) = offers(wb);
    setting_choices(store, hello)
}

/// The Settings entry's value in this window (`null` until the vault's form is known).
pub fn setting_value_here(wb: &Workbench) -> Value {
    let s = wb.agent.custom.vault.snap.as_deref();
    s.and_then(|s| setting_value(&s.vault, s.kind)).map_or(Value::Null, |v| Value::String(v.into()))
}

/// A choice in the Settings entry: never written to a settings file; it starts the switch the
/// Vault view's menu starts (the vault loaded first), or does nothing for the vault's own form.
pub fn choose_from_setting(wb: &mut Workbench, cx: &mut Cx, chosen: &str) {
    if guest(wb) {
        return wb.notify(Level::Info, unlock::GUEST);
    }
    let Some(chosen) = [SETTING_STORE, SETTING_PASSPHRASE, SETTING_HELLO].into_iter().find(|c| *c == chosen) else { return };
    unlock::after_load(wb, cx, move |wb, cx| {
        let Some((state, kind)) = vault(wb) else { return };
        if let VaultState::Failed(why) = &state {
            let t = unlock::failed_sentence(wb, why);
            return wb.notify(Level::Error, &t);
        }
        let (store, hello) = (offered(wb), super::hello::offered(wb));
        if !setting_choices(store, hello).contains(&chosen) {
            return wb.notify(Level::Info, if chosen == SETTING_HELLO { super::hello::NOT_OFFERED } else { NOT_OFFERED });
        }
        if let Some(cmd) = setting_command(&state, kind, chosen) {
            wb.run_command(cx, cmd, &Value::Null);
        }
    });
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
        Some(s) if !guest(wb) => {
            let mut v = menu_entries(&s.vault, s.kind, offered(wb));
            // Windows Hello's entries before Lock (Lock stays last)
            let at = v.iter().position(|e| matches!(e, MenuEntry::Item { command, .. } if command == "vault.lock")).unwrap_or(v.len());
            let hello = super::hello::entries(wb);
            v.splice(at..at, hello);
            v
        }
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

/// The palette lists Stop Requiring a Passphrase... exactly where the menu offers it.
fn stop_listed(wb: &Workbench) -> bool {
    entries(wb).iter().any(|e| matches!(e, MenuEntry::Item { command, .. } if command == "vault.stopRequiringPassphrase"))
}

/// The palette lists Use This Vault... only while a replaced vault waits.
fn use_listed(wb: &Workbench) -> bool {
    !guest(wb) && unlock::flags(wb).form_changed
}

/// The palette lists Unlock with Passphrase... only while an unfinished change waits.
fn recover_listed(wb: &Workbench) -> bool {
    !guest(wb) && unlock::flags(wb).recoverable
}

/// The palette lists Lock When Idle... exactly where the menu offers it.
fn lock_idle_listed(wb: &Workbench) -> bool {
    entries(wb).iter().any(|e| matches!(e, MenuEntry::Item { command, .. } if command == "vault.lockWhenIdle"))
}

/// A command's body (run only outside a guest window; it reads no argument).
type Action = fn(&mut Workbench, &mut Cx);

/// The commands of this file: id, title, body, when the palette lists it (never
/// where it would only say it cannot; still runnable by id).
#[allow(clippy::type_complexity)]
const COMMANDS: [(&str, &str, Action, fn(&Workbench) -> bool); 5] = [
    ("vault.requirePassphrase", REQUIRE_TITLE, |wb, cx| unlock::after_load(wb, cx, require_passphrase), require_listed),
    ("vault.stopRequiringPassphrase", STOP_TITLE, |wb, cx| unlock::after_load(wb, cx, stop_requiring_passphrase), stop_listed),
    ("vault.useKeyStoreVault", USE_LINK, |wb, cx| unlock::after_load(wb, cx, use_key_store_vault), use_listed),
    ("vault.recoverWithPassphrase", RECOVER_LINK, |wb, cx| unlock::after_load(wb, cx, recover), recover_listed),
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
    // (its own registration: a choice of its menu comes back as its argument)
    wb.commands.register(Cmd::new("vault.lockWhenIdle", LOCK_IDLE_TITLE, lock_when_idle).category("Vault").palette_when(lock_idle_listed));
}

/// Lock When Idle...: in a guest window refused; a choice of the menu this window opened (its
/// token, taken once: no other argument chooses a value); on the test-only path (`vault.test.
/// confirmed`) `minutes` sent as it is, so the service's own refusals are reachable; otherwise
/// the vault opened first, then the menu at the "..." button.
fn lock_when_idle(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    if guest(wb) {
        return wb.notify(Level::Info, unlock::GUEST);
    }
    if let Some(token) = a.get("menu").and_then(Value::as_u64) {
        let ours = st(wb).idle_menu.take() == Some(token);
        let choice = a.get("i").and_then(Value::as_u64).and_then(|i| IDLE_CHOICES.get(usize::try_from(i).ok()?));
        if let (true, Some((_, minutes))) = (ours, choice) {
            set_auto_lock(wb, *minutes);
        }
        return;
    }
    if let Some(m) = a.get("minutes").filter(|_| st(wb).test_confirmed) {
        // (a value the service does not offer stays one: it refuses it)
        let minutes = m.as_u64().map(|n| u32::try_from(n).unwrap_or(u32::MAX));
        return set_auto_lock(wb, minutes);
    }
    unlock::after_load(wb, cx, |wb, cx| {
        let Some((state, kind)) = vault(wb) else { return };
        match (&state, kind) {
            (VaultState::Failed(why), _) => {
                let t = unlock::failed_sentence(wb, why);
                wb.notify(Level::Error, &t)
            }
            (_, Some(KeyKind::Passphrase | KeyKind::UserKey)) => unlock::with_vault_or(wb, cx, |wb, _| open_idle_menu(wb), |_| {}),
            _ => wb.notify(Level::Info, ferrum_vault::service::AUTO_LOCK_NEEDS_PASSPHRASE),
        }
    });
}

/// The Lock When Idle menu at the view's "..." button (or where the pointer is), the current
/// choice checked; each entry carries this menu's fresh token.
fn open_idle_menu(wb: &mut Workbench) {
    let Some(current) = wb.agent.custom.vault.snap.as_deref().filter(|s| matches!(s.vault, VaultState::Open) && matches!(s.kind, Some(KeyKind::Passphrase | KeyKind::UserKey))).map(|s| s.auto_lock) else { return };
    let token = {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(wb.agent.custom.vault.idle_arms);
        h.finish()
    };
    st(wb).idle_menu = Some(token);
    let entries = IDLE_CHOICES.iter().enumerate().map(|(i, (label, _))| MenuEntry::with_args(label, "vault.lockWhenIdle", json!({"menu": token, "i": i}))).collect();
    let more = wb.agent.custom.vault.tree.painted_acts.iter().find(|a| a.0 == super::view::SECTION_MENU).map(|a| a.2);
    let at = match more {
        Some(r) => ferrum_gfx::Point::new(r.x, r.bottom() + wb.m.px(4.0)),
        None => wb.pointer.unwrap_or(ferrum_gfx::Point::new(wb.m.px(40.0), wb.m.px(40.0))),
    };
    wb.open_context_menu(at, entries);
    if let Some(menu) = wb.context_menu.as_mut() {
        menu.checked = IDLE_CHOICES.iter().position(|c| c.1 == current).into_iter().collect();
    }
}

/// The checked entry of the Lock When Idle menu while it is open (`/vault/idleLock/checked`).
pub(super) fn idle_menu_checked(wb: &Workbench) -> Option<String> {
    let token = wb.agent.custom.vault.idle_menu?;
    let m = wb.context_menu.as_ref()?;
    let ours = m.entries.iter().any(|e| matches!(e, MenuEntry::Item { command, args, .. } if command == "vault.lockWhenIdle" && args.get("menu").and_then(Value::as_u64) == Some(token)));
    let i = *m.checked.first()?;
    match m.entries.get(i) {
        Some(MenuEntry::Item { label, .. }) if ours => Some(label.clone()),
        _ => None,
    }
}

/// `SetAutoLock`: the service refuses what it does not allow (a locked or key-store vault, an odd
/// value); its answer's failure is shown.
fn set_auto_lock(wb: &mut Workbench, minutes: Option<u32>) {
    send(wb, Command::SetAutoLock { minutes }, |wb, _, r| {
        if let Err(f) = r {
            fail(wb, &f);
        }
    });
}

/// Require a Passphrase...: a key-store vault, or no vault, where a store is offered.
fn require_passphrase(wb: &mut Workbench, _cx: &mut Cx) {
    if st(wb).switching {
        return wb.notify(Level::Info, SWITCHING);
    }
    let Some((state, kind)) = vault(wb) else { return };
    let existing = match (&state, kind) {
        (VaultState::Failed(why), _) => {
            let t = unlock::failed_sentence(wb, why);
            return wb.notify(Level::Error, &t);
        }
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

/// Stop Requiring a Passphrase...: a passphrase vault where a store is offered. The dialog, then
/// the current passphrase in the off prompt (also for an open vault: the service checks it
/// again), then `StopRequiringPassphrase`.
fn stop_requiring_passphrase(wb: &mut Workbench, _cx: &mut Cx) {
    if st(wb).switching {
        return wb.notify(Level::Info, SWITCHING);
    }
    let Some((state, kind)) = vault(wb) else { return };
    match (&state, kind) {
        (VaultState::Failed(why), _) => {
            let t = unlock::failed_sentence(wb, why);
            return wb.notify(Level::Error, &t);
        }
        (_, Some(KeyKind::Passphrase)) if !offered(wb) => return wb.notify(Level::Info, NOT_OFFERED),
        (_, Some(KeyKind::Passphrase)) => {}
        _ => return wb.notify(Level::Info, NOT_PASSPHRASE),
    }
    let m = Modal::new(OFF_TITLE, &off_detail(store()), &[STOP_BUTTON, "Cancel"], 1, |wb, _, i| {
        if i == 0 {
            ask_off(wb, OFF_PROMPT);
        }
    })
    .irreversible(0);
    super::show_modal(wb, m);
}

/// The off prompt (`message`: [`OFF_PROMPT`], or [`unlock::WRONG`] after a wrong one); Escape
/// sends nothing and says nothing.
fn ask_off(wb: &mut Workbench, message: &str) {
    unlock::prompt(wb, Asking::Off, message, None, None, None, |wb, _, current| {
        if send(wb, Command::StopRequiringPassphrase { current }, |wb, _, r| off_answer(wb, r)) != 0 {
            st(wb).switching = true;
        }
    });
}

/// What the off's answer says.
fn off_answer(wb: &mut Workbench, r: Result<ferrum_vault::service::Outcome, ferrum_vault::service::Failure>) {
    st(wb).switching = false;
    if let Err(f) = &r {
        if f.code == FailureCode::WrongPassphrase {
            return ask_off(wb, unlock::WRONG);
        }
        if matches!(f.code, FailureCode::ForeignKeyItem | FailureCode::NoKeyStore) {
            st(wb).error = Some(f.message.clone());
        }
    }
    match (off_said(&r, store()), r) {
        (Some((level, said)), _) => wb.notify(level, &said),
        (None, Err(f)) => fail(wb, &f),
        (None, Ok(_)) => {}
    }
}

/// The toast of the off's answer; `None` where another path speaks (a wrong passphrase asks
/// again; an unnamed failure goes to `fail`).
fn off_said(r: &Result<ferrum_vault::service::Outcome, ferrum_vault::service::Failure>, store: &str) -> Option<(Level, String)> {
    match r {
        Ok(_) => Some((Level::Info, off_done(store))),
        Err(f) => match f.code {
            FailureCode::Reopen => Some((Level::Warning, off_reopen(store))),
            FailureCode::NoKeyStore => Some((Level::Error, no_store(store))),
            FailureCode::ForeignKeyItem => Some((Level::Error, foreign_item(store, f.message.ends_with("(legacy)")))),
            _ => None,
        },
    }
}

/// Use This Vault...: while a passphrase vault this window knew was replaced by one that needs
/// none, the dialog; only its confirmation sends `AcceptKeyStoreVault`.
fn use_key_store_vault(wb: &mut Workbench, _cx: &mut Cx) {
    if st(wb).switching {
        return wb.notify(Level::Info, SWITCHING);
    }
    if !unlock::flags(wb).form_changed {
        return wb.notify(Level::Info, NOTHING_REPLACED);
    }
    let m = Modal::new(USE_TITLE, &use_detail(store()), &[USE_BUTTON, "Cancel"], 1, |wb, _, i| {
        if i != 0 {
            return;
        }
        let sent = send(wb, Command::AcceptKeyStoreVault, |wb, _, r| {
            st(wb).switching = false;
            if let Err(f) = r {
                fail(wb, &f);
            }
        });
        if sent != 0 {
            st(wb).switching = true;
        }
    })
    .irreversible(0);
    super::show_modal(wb, m);
}

/// Unlock with Passphrase...: while a change of protection did not finish, the recovery prompt,
/// then `RecoverWithPassphrase`.
fn recover(wb: &mut Workbench, _cx: &mut Cx) {
    if st(wb).switching {
        return wb.notify(Level::Info, SWITCHING);
    }
    if !unlock::flags(wb).recoverable {
        return wb.notify(Level::Info, NOTHING_TO_RECOVER);
    }
    ask_recover(wb, RECOVER_PROMPT);
}

/// The recovery prompt; a wrong passphrase asks again, Escape sends nothing. The service's
/// refusal of a copy older than this window's vault is shown as it is.
fn ask_recover(wb: &mut Workbench, message: &str) {
    unlock::prompt(wb, Asking::Recover, message, None, None, None, |wb, _, passphrase| {
        let sent = send(wb, Command::RecoverWithPassphrase { passphrase }, |wb, _, r| {
            st(wb).switching = false;
            match r {
                Ok(_) => wb.notify(Level::Info, RECOVERED),
                Err(f) if f.code == FailureCode::WrongPassphrase => ask_recover(wb, unlock::WRONG),
                Err(f) => fail(wb, &f),
            }
        });
        if sent != 0 {
            st(wb).switching = true;
        }
    });
}

/// Start Over for the passphrase form (Start Over's dialog was confirmed): the new passphrase
/// twice, then `StartOverWithPassphrase`; Escape at a prompt sends nothing and moves nothing.
pub(super) fn start_over_with_passphrase(wb: &mut Workbench) {
    unlock::ask_new_twice(wb, None, None, |wb, new| {
        let sent = send(wb, Command::StartOverWithPassphrase { new }, |wb, _, r| {
            st(wb).switching = false;
            if let Err(f) = r {
                fail(wb, &f);
            }
        });
        if sent != 0 {
            st(wb).switching = true;
        }
    });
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
    let f = unlock::flags(wb);
    json!({ "status": status(wb), "offered": offered, "leftover": leftover(wb).is_some(), "formChanged": f.form_changed, "recoverable": f.recoverable,
           // the Protection row says Locked (and draws the lock glyph)
           "rowLocked": row(wb).is_some_and(|r| r.locked) })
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

    /// Where Windows Hello is offered, the Protection row says how the key is protected, by form.
    #[test]
    fn the_protection_row_says_how_the_key_is_protected() {
        use ferrum_vault::user_key::Hardware;
        let s = "Windows Credential Manager";
        assert_eq!(protection_sentence(Some(KeyKind::KeyStore), None, s).as_deref(), Some("Protection: Windows Credential Manager. Any program running as you can read the key."));
        assert_eq!(protection_sentence(Some(KeyKind::Passphrase), None, s).as_deref(), Some("Protection: passphrase."));
        assert_eq!(protection_sentence(Some(KeyKind::UserKey), Some(Hardware::Tpm), s).as_deref(), Some("Protection: Windows Hello (TPM)."));
        assert_eq!(protection_sentence(Some(KeyKind::UserKey), Some(Hardware::Unknown), s).as_deref(), Some("Protection: Windows Hello."));
        assert_eq!(protection_sentence(Some(KeyKind::UserKey), None, s).as_deref(), Some("Protection: Windows Hello."));
        let soft = protection_sentence(Some(KeyKind::UserKey), Some(Hardware::Software), s).unwrap();
        assert!(soft.starts_with("Protection: Windows Hello. ") && soft.ends_with(super::super::hello::SOFTWARE), "{soft}");
        assert_eq!(protection_sentence(None, None, s), None, "no vault yet: the form's sentence stays");
    }

    /// Lock When Idle's refusal names both forms it is for.
    #[test]
    fn lock_when_idle_refusal_names_passphrase_and_windows_hello() {
        assert_eq!(ferrum_vault::service::AUTO_LOCK_NEEDS_PASSPHRASE, "Lock When Idle needs a passphrase or Windows Hello vault.");
    }

    /// The Protection row's one action, by state and form; none where Windows Hello is not
    /// offered (no dead buttons), for a vault that does not open, or a locked Windows Hello vault
    /// (its banner offers Unlock).
    #[test]
    fn the_protection_row_action_by_state_and_form() {
        let use_hello = Some((USE_HELLO_LINK, "vault.requireWindowsHello"));
        let change = Some((CHANGE_LINK, "vault.changeProtection"));
        for state in [VaultState::Locked, VaultState::Open] {
            assert_eq!(protection_action(&state, Some(KeyKind::KeyStore), true), use_hello, "{state:?}");
            assert_eq!(protection_action(&state, Some(KeyKind::Passphrase), true), use_hello, "{state:?}");
            for kind in [Some(KeyKind::KeyStore), Some(KeyKind::Passphrase), Some(KeyKind::UserKey), None] {
                assert_eq!(protection_action(&state, kind, false), None, "not offered: {state:?} {kind:?}");
            }
        }
        assert_eq!(protection_action(&VaultState::Open, Some(KeyKind::UserKey), true), change);
        assert_eq!(protection_action(&VaultState::Locked, Some(KeyKind::UserKey), true), None);
        assert_eq!(protection_action(&VaultState::Failed("x".into()), Some(KeyKind::KeyStore), true), None);
        assert_eq!(protection_action(&VaultState::None { setup: Setup::KeyStore }, None, true), None);
        assert_eq!(USE_HELLO_LINK, "Use Windows Hello");
        assert_eq!(CHANGE_LINK, "Change...");
    }

    /// While locked the row says so with the form (a passphrase or a Windows Hello vault); an
    /// open vault, a key-store vault, no vault and one that does not open keep their sentence.
    #[test]
    fn the_locked_row_names_the_lock_and_the_form() {
        use ferrum_vault::user_key::Hardware;
        let locked = VaultState::Locked;
        assert_eq!(locked_sentence(&locked, Some(KeyKind::Passphrase), None).as_deref(), Some("Locked. Unlocks with your passphrase."));
        assert_eq!(locked_sentence(&locked, Some(KeyKind::UserKey), Some(Hardware::Tpm)).as_deref(), Some("Locked. Unlocks with Windows Hello."));
        assert_eq!(locked_sentence(&locked, Some(KeyKind::UserKey), None).as_deref(), Some("Locked. Unlocks with Windows Hello."));
        assert_eq!(locked_sentence(&locked, Some(KeyKind::UserKey), Some(Hardware::Software)), Some(format!("Locked. Unlocks with Windows Hello. {}", super::super::hello::SOFTWARE)));
        assert_eq!(locked_sentence(&locked, Some(KeyKind::KeyStore), None), None, "a key-store vault opens by itself");
        assert_eq!(locked_sentence(&locked, None, None), None);
        for kind in [Some(KeyKind::KeyStore), Some(KeyKind::Passphrase), Some(KeyKind::UserKey), None] {
            for state in [VaultState::Open, VaultState::Failed("x".into()), VaultState::None { setup: Setup::KeyStore }] {
                assert_eq!(locked_sentence(&state, kind, None), None, "{state:?} {kind:?}");
            }
        }
    }

    /// The row's actions by (state, form, Windows Hello offered): Lock first on an open
    /// passphrase or Windows Hello vault, then Change... / Use Windows Hello where offered; the
    /// Unlock actions on a locked one; never Lock on a key-store vault.
    #[test]
    fn the_row_actions_by_state_form_and_offer() {
        let lock = ("Lock", "vault.lock");
        let unlock = ("Unlock...", "vault.unlock");
        let hello = ("Unlock with Windows Hello", "vault.unlock");
        let recovery = ("Unlock with Recovery Key...", "vault.unlockWithRecoveryKey");
        let use_hello = (USE_HELLO_LINK, "vault.requireWindowsHello");
        let change = (CHANGE_LINK, "vault.changeProtection");
        let (open, locked) = (VaultState::Open, VaultState::Locked);
        let pp = Some(KeyKind::Passphrase);
        let uk = Some(KeyKind::UserKey);
        let ks = Some(KeyKind::KeyStore);
        let none: Vec<(&str, &str)> = Vec::new();
        // open
        assert_eq!(row_actions(&open, pp, true), [lock, use_hello]);
        assert_eq!(row_actions(&open, pp, false), [lock]);
        assert_eq!(row_actions(&open, uk, true), [lock, change]);
        assert_eq!(row_actions(&open, uk, false), [lock]);
        assert_eq!(row_actions(&open, ks, true), [use_hello]);
        assert_eq!(row_actions(&open, ks, false), none);
        // locked
        assert_eq!(row_actions(&locked, pp, true), [unlock, use_hello]);
        assert_eq!(row_actions(&locked, pp, false), [unlock]);
        assert_eq!(row_actions(&locked, uk, true), [hello, recovery]);
        assert_eq!(row_actions(&locked, uk, false), [hello, recovery]);
        assert_eq!(row_actions(&locked, ks, true), [use_hello]);
        assert_eq!(row_actions(&locked, ks, false), none);
        // no vault, one that does not open
        for offered in [true, false] {
            assert_eq!(row_actions(&VaultState::None { setup: Setup::KeyStore }, None, offered), none);
            for kind in [pp, uk, ks, None] {
                assert_eq!(row_actions(&VaultState::Failed("x".into()), kind, offered), none, "{kind:?}");
            }
        }
        assert_eq!(LOCK_LINK, "Lock");
        assert_eq!(LOCKED_SWITCH_TIP, "The vault is locked. This setting is kept; nothing can use the key until you unlock.");
    }

    /// The Settings entry shows the vault's actual form, offers what this system offers, and a
    /// choice runs the Vault's own guided switch (nothing for the current form).
    #[test]
    fn the_settings_entry_fronts_the_vault_form() {
        let none = VaultState::None { setup: Setup::KeyStore };
        let no_keyring = VaultState::None { setup: Setup::Passphrase { why: "no keyring".into() } };
        assert_eq!(setting_value(&VaultState::Open, Some(KeyKind::KeyStore)), Some(SETTING_STORE));
        assert_eq!(setting_value(&VaultState::Locked, Some(KeyKind::Passphrase)), Some(SETTING_PASSPHRASE));
        assert_eq!(setting_value(&VaultState::Locked, Some(KeyKind::UserKey)), Some(SETTING_HELLO));
        assert_eq!(setting_value(&none, None), Some(SETTING_STORE));
        assert_eq!(setting_value(&no_keyring, None), Some(SETTING_PASSPHRASE));
        assert_eq!(setting_value(&VaultState::Failed("x".into()), Some(KeyKind::KeyStore)), None);
        assert_eq!(setting_value(&VaultState::Locked, None), None);
        // the choices: Windows Hello only where offered; nothing to choose where nothing is
        assert_eq!(setting_choices(true, true), [SETTING_STORE, SETTING_PASSPHRASE, SETTING_HELLO]);
        assert_eq!(setting_choices(true, false), [SETTING_STORE, SETTING_PASSPHRASE]);
        assert_eq!(setting_choices(false, true), [SETTING_PASSPHRASE, SETTING_HELLO]);
        assert!(setting_choices(false, false).is_empty());
        // a choice runs the same command as the menu
        let open = VaultState::Open;
        assert_eq!(setting_command(&open, Some(KeyKind::KeyStore), SETTING_STORE), None, "already");
        assert_eq!(setting_command(&open, Some(KeyKind::KeyStore), SETTING_PASSPHRASE), Some("vault.requirePassphrase"));
        assert_eq!(setting_command(&open, Some(KeyKind::KeyStore), SETTING_HELLO), Some("vault.requireWindowsHello"));
        assert_eq!(setting_command(&open, Some(KeyKind::Passphrase), SETTING_STORE), Some("vault.stopRequiringPassphrase"));
        assert_eq!(setting_command(&open, Some(KeyKind::Passphrase), SETTING_PASSPHRASE), None, "already");
        assert_eq!(setting_command(&open, Some(KeyKind::Passphrase), SETTING_HELLO), Some("vault.requireWindowsHello"));
        assert_eq!(setting_command(&open, Some(KeyKind::UserKey), SETTING_STORE), Some("vault.stopWindowsHello"));
        assert_eq!(setting_command(&open, Some(KeyKind::UserKey), SETTING_PASSPHRASE), Some("vault.stopWindowsHello"));
        assert_eq!(setting_command(&VaultState::Locked, Some(KeyKind::UserKey), SETTING_HELLO), None, "already");
        assert_eq!(setting_command(&none, None, SETTING_PASSPHRASE), Some("vault.requirePassphrase"));
        assert_eq!(setting_command(&none, None, SETTING_STORE), None, "already");
        assert_eq!(setting_command(&VaultState::Failed("x".into()), Some(KeyKind::KeyStore), SETTING_PASSPHRASE), None);
        assert_eq!(setting_command(&open, Some(KeyKind::KeyStore), "other"), None);
    }

    /// 5.6's entries by state: Require for a key-store vault or none where offered, Change
    /// Passphrase for a passphrase vault, Lock for an open one.
    #[test]
    fn the_menu_entries_by_state() {
        let none = VaultState::None { setup: Setup::KeyStore };
        assert_eq!(labels(&menu_entries(&none, None, true)), [REQUIRE_TITLE]);
        assert!(labels(&menu_entries(&none, None, false)).is_empty());
        assert_eq!(labels(&menu_entries(&VaultState::Locked, Some(KeyKind::KeyStore), true)), [REQUIRE_TITLE]);
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::KeyStore), true)), [REQUIRE_TITLE, "Lock"]);
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::KeyStore), false)), ["Lock"]);
        // Stop Requiring a Passphrase... for a passphrase vault where a store is offered
        assert_eq!(labels(&menu_entries(&VaultState::Locked, Some(KeyKind::Passphrase), true)), [STOP_TITLE, "Change Passphrase..."]);
        // Lock When Idle... for an open passphrase vault
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::Passphrase), true)), [STOP_TITLE, "Change Passphrase...", LOCK_IDLE_TITLE, "Lock"]);
        assert!(labels(&menu_entries(&VaultState::Failed(ferrum_vault::service::FORM_CHANGED.into()), Some(KeyKind::KeyStore), true)).is_empty());
        // Lock When Idle... for an open passphrase vault, store offered or not
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::Passphrase), false)), ["Change Passphrase...", LOCK_IDLE_TITLE, "Lock"]);
        assert!(labels(&menu_entries(&VaultState::Failed("x".into()), Some(KeyKind::KeyStore), true)).is_empty());
        // no store answered at setup: the no-keyring banner offers Set Passphrase...
        assert!(labels(&menu_entries(&VaultState::None { setup: Setup::Passphrase { why: "no keyring".into() } }, None, true)).is_empty());
    }

    /// A guest window refuses every command of this file, and only a guest window (a guest check on one command only is caught here; end to end the collaboration layer refuses `vault.*`
    /// first, so only this test sees the commands' own check).
    #[test]
    fn every_command_refuses_in_a_guest_window() {
        // the commands
        assert_eq!(COMMANDS.map(|c| c.0), ["vault.requirePassphrase", "vault.stopRequiringPassphrase", "vault.useKeyStoreVault", "vault.recoverWithPassphrase", "vault.removeLeftoverKey"]);
        for (id, _, _, _) in COMMANDS {
            assert_eq!(refusal(true, id), Some(unlock::GUEST), "{id}");
            assert_eq!(refusal(false, id), None, "{id}");
        }
    }

    /// Start Over in a replaced vault: the other window's vault is moved aside and stays
    /// openable; where the next vault's key goes to the store, it gets an entry of its own and
    /// the other vault's entry is kept, and the dialog says so (never that it is replaced).
    #[test]
    fn start_over_notes_say_what_becomes_of_a_replaced_vault() {
        let n = start_over_notes(true, false, NextForm::Passphrase);
        // and Lock When Idle's note last
        assert_eq!(n, [REPLACED_MOVED.to_string(), NEXT_PASSPHRASE.to_string(), LOCK_IDLE_NEVER.to_string()]);
        for next in [NextForm::Unchanged, NextForm::KeyStore, NextForm::Unknown] {
            let n = start_over_notes(true, false, next);
            assert_eq!(n[0], replaced_lost(store()), "{next:?}");
            assert!(!n.contains(&REPLACED_MOVED.to_string()), "{next:?}");
            assert!(n[0].contains("can still be opened") && !n[0].contains("never be opened") && !n[0].contains("replaces"), "{next:?}");
        }
        assert!(start_over_notes(false, false, NextForm::Unchanged).is_empty());
        // (m3) the unfinished change's sentence says Start Over ends that way out
        let n = start_over_notes(false, true, NextForm::Unchanged);
        assert_eq!(n, [UNFINISHED_KEPT.to_string()]);
        assert!(UNFINISHED_KEPT.ends_with("Start Over moves that file aside too."), "{UNFINISHED_KEPT}");
    }

    /// Start Over cannot read the locked vault's Lock When Idle, so a passphrase vault
    /// next says the new vault's is Never; no other next form says it (the setting is the
    /// passphrase vault's).
    #[test]
    fn start_over_says_lock_when_idle_returns_to_never() {
        for (form_changed, recoverable) in [(false, false), (true, false), (false, true)] {
            let n = start_over_notes(form_changed, recoverable, NextForm::Passphrase);
            assert_eq!(n.last(), Some(&LOCK_IDLE_NEVER.to_string()), "{n:?}");
            assert_eq!(n[n.len() - 2], NEXT_PASSPHRASE, "{n:?}");
        }
        for next in [NextForm::Unchanged, NextForm::KeyStore, NextForm::Unknown] {
            assert!(!start_over_notes(false, false, next).contains(&LOCK_IDLE_NEVER.to_string()), "{next:?}");
        }
        assert_eq!(LOCK_IDLE_NEVER, "Lock When Idle is Never in the new vault.");
    }

    /// What the off's answer says, by answer: the Reopen path is a Warning of its own; a wrong
    /// passphrase and an unnamed failure say nothing here (asked again; `fail`).
    #[test]
    fn the_off_answer_says_what_happened() {
        use ferrum_vault::service::{Failure, Outcome};
        let s = "Windows Credential Manager";
        let err = |code, m: &str| -> Result<Outcome, Failure> { Err(Failure { code, message: m.into() }) };
        assert_eq!(off_said(&Ok(Outcome::Done), s), Some((Level::Info, off_done(s))));
        assert_eq!(off_said(&err(FailureCode::Reopen, "x"), s), Some((Level::Warning, off_reopen(s))));
        assert_eq!(off_said(&err(FailureCode::NoKeyStore, "x"), s), Some((Level::Error, no_store(s))));
        assert_eq!(off_said(&err(FailureCode::ForeignKeyItem, "an entry (current)"), s), Some((Level::Error, foreign_item(s, false))));
        assert_eq!(off_said(&err(FailureCode::ForeignKeyItem, "an entry (legacy)"), s), Some((Level::Error, foreign_item(s, true))));
        assert_eq!(off_said(&err(FailureCode::WrongPassphrase, "x"), s), None);
        assert_eq!(off_said(&err(FailureCode::Io, "x"), s), None);
        assert!(off_reopen(s).contains("could not be read back") && !off_reopen(s).contains("no longer asks"));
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
