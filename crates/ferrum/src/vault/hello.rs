//! Windows Hello in the app (5.7): Unlock with Windows Hello... (turn it on, from a key-store or
//! a passphrase vault), Set Up Windows Hello Again... (an open Windows Hello vault: a new key and
//! a new recovery key), Stop Using Windows Hello... (to a passphrase, or back to Credential
//! Manager), Unlock with Recovery Key..., and the Unlock of a locked Windows Hello vault.
//!
//! * Also offered by the Protection row (Use Windows Hello; Change... on an open Windows Hello
//!   vault: [`change_entries`]) and Settings' "Protect the Vault with" (see `protect`).
//! * Offered where the service has a user key (`Snapshot::user_key_offered`: Windows) and the
//!   Vault feature is on. A Windows Hello vault met elsewhere still offers its recovery key.
//! * Never forced, never silent: each switch is a dialog whose default is Cancel. Turning it on
//!   shows the recovery key once, then asks for its last group before anything is sent; the key
//!   goes from this file straight into the command and is never written anywhere by Ferrum.
//! * The Windows Hello prompt is Windows' own window. While the service waits for it the status
//!   row says [`WAITING`]. An agent's call never asks for it (the service answers
//!   `vault_locked`); only the user's Unlock, a switch, or an action the user started does.

use super::unlock::{self, Asking, guest, vault};
use super::{fail, send, st};
use crate::menu::MenuEntry;
use crate::modal::Modal;
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_vault::recovery::RecoveryKey;
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::{Command, Failure, FailureCode, Outcome, VaultState};
use ferrum_vault::user_key::Hardware;
use ferrum_vault::vault_file::KeyKind;
use serde_json::{Value, json};

/// The menu and palette title of `vault.requireWindowsHello` on a vault that does not use it.
pub const ON_TITLE: &str = "Unlock with Windows Hello...";
/// The same command on an open Windows Hello vault.
pub const AGAIN_TITLE: &str = "Set Up Windows Hello Again...";
/// `vault.stopWindowsHello`.
pub const OFF_TITLE: &str = "Stop Using Windows Hello...";
/// `vault.unlockWithRecoveryKey`.
pub const RECOVERY_TITLE: &str = "Unlock with Recovery Key...";
/// The banner's link that unlocks a locked Windows Hello vault (`vault.unlock`).
pub const UNLOCK_LINK: &str = "Unlock with Windows Hello";
/// The status row while the service waits for Windows Hello.
pub const WAITING: &str = "Waiting for Windows Hello...";
/// The status row of a Windows Hello vault.
pub const STATUS: &str = "Unlocks with Windows Hello.";
/// Added to it when Windows keeps the key in software.
pub const SOFTWARE: &str = "Its key is not in a security chip (TPM): Windows keeps it in software.";

const QUESTION_ON: &str = "Unlock the vault with Windows Hello?";
const QUESTION_AGAIN: &str = "Set up Windows Hello again?";
const IDLE_SET: &str = "The vault locks after 15 minutes without use; change it with Lock When Idle.";
/// A locked passphrase vault: its Lock When Idle is inside the file, not known before the Unlock.
const IDLE_UNKNOWN: &str = "The vault keeps its Lock When Idle time, or locks after 15 minutes without use if it is Never; change it with Lock When Idle.";
const CONTINUE: &str = "Continue...";
const SAVED: &str = "I Saved It";
const COPY: &str = "Copy";
const QUESTION_KEY: &str = "Save your recovery key";
const CONFIRM_PROMPT: &str = "Type the last group of the recovery key (the last 4 characters)";
const NO_MATCH: &str = "That is not the last group of the recovery key. Look at it again.";
const CURRENT_PROMPT: &str = "Current vault passphrase, to turn on Windows Hello";
const RECOVERY_PROMPT: &str = "Recovery key (28 letters and digits)";
const QUESTION_OFF: &str = "Stop using Windows Hello?";
const TO_PASSPHRASE: &str = "Use a Passphrase...";
const TO_STORE: &str = "Use Credential Manager";
/// Done.
pub const ON_DONE: &str = "The vault now unlocks with Windows Hello. Keep the recovery key somewhere safe.";
const ON_REOPEN: &str = "The vault now unlocks with Windows Hello. Unlock it to finish.";
const OFF_PASSPHRASE_DONE: &str = "The vault no longer uses Windows Hello; it needs your passphrase.";
const OFF_STORE_DONE: &str = "The vault no longer uses Windows Hello; its key is kept in Windows Credential Manager.";
pub(super) const NOT_OFFERED: &str = "Windows Hello is available on Windows only.";
const UNLOCK_FIRST: &str = "Unlock the vault first.";
const NOT_HELLO: &str = "The vault does not use Windows Hello.";
const ALREADY: &str = "The vault already unlocks with Windows Hello. Unlock it to set it up again.";

/// The recovery key's check for the prompt: well formed, no typo (a fn: it captures nothing).
fn check_recovery(s: &str) -> Result<(), String> {
    RecoveryKey::parse(s).map(|_| ()).map_err(|e| e.to_string())
}

/// Windows Hello is offered in this window: the service has a user key, and the Vault is on.
pub fn offered(wb: &Workbench) -> bool {
    let c = &wb.agent.custom.vault;
    c.svc.is_some() && c.snap.as_deref().is_some_and(|s| s.user_key_offered) && wb.features.on(crate::features::Feature::Vault)
}

/// The status row's sentence for a Windows Hello vault (None for another kind).
pub fn status_sentence(kind: Option<KeyKind>, hardware: Option<Hardware>) -> Option<String> {
    (kind == Some(KeyKind::UserKey)).then(|| if hardware == Some(Hardware::Software) { format!("{STATUS} {SOFTWARE}") } else { STATUS.to_string() })
}

/// The status row for this window: [`WAITING`] while the service waits, else the form's.
pub fn status(wb: &Workbench) -> Option<String> {
    if wb.agent.custom.vault.hello_waiting {
        return Some(WAITING.into());
    }
    let s = wb.agent.custom.vault.snap.as_deref()?;
    status_sentence(s.kind, s.user_key_hardware)
}

/// The "..." menu's Windows Hello entries, by state (they go before Lock).
pub fn menu_entries(state: &VaultState, kind: Option<KeyKind>, offered: bool) -> Vec<MenuEntry> {
    let mut out = Vec::new();
    let open = matches!(state, VaultState::Open);
    match kind {
        _ if matches!(state, VaultState::Failed(_)) => {}
        Some(KeyKind::KeyStore | KeyKind::Passphrase) if offered => out.push(MenuEntry::item(ON_TITLE, "vault.requireWindowsHello")),
        Some(KeyKind::UserKey) if open => {
            if offered {
                out.push(MenuEntry::item(AGAIN_TITLE, "vault.requireWindowsHello"));
            }
            out.push(MenuEntry::item(OFF_TITLE, "vault.stopWindowsHello"));
            out.push(MenuEntry::item(super::protect::LOCK_IDLE_TITLE, "vault.lockWhenIdle"));
        }
        Some(KeyKind::UserKey) => out.push(MenuEntry::item(RECOVERY_TITLE, "vault.unlockWithRecoveryKey")),
        _ => {}
    }
    out
}

/// The Protection row's Change... (`vault.changeProtection`): a menu of an open Windows Hello
/// vault's choices.
pub const CHANGE_COMMAND: &str = "vault.changeProtection";
/// Its palette title.
pub const CHANGE_TITLE: &str = "Change Vault Protection...";

/// Change...'s menu: Stop Using Windows Hello..., Set Up Windows Hello Again... (where offered),
/// Lock When Idle....
pub fn change_entries(offered: bool) -> Vec<MenuEntry> {
    let mut out = vec![MenuEntry::item(OFF_TITLE, "vault.stopWindowsHello")];
    if offered {
        out.push(MenuEntry::item(AGAIN_TITLE, "vault.requireWindowsHello"));
    }
    out.push(MenuEntry::item(super::protect::LOCK_IDLE_TITLE, "vault.lockWhenIdle"));
    out
}

/// Change...: the menu where the pointer is (the link just clicked), for an open Windows Hello
/// vault; otherwise it says why not.
fn change(wb: &mut Workbench, _cx: &mut Cx) {
    match vault(wb) {
        Some((VaultState::Open, Some(KeyKind::UserKey))) => {}
        Some((_, Some(KeyKind::UserKey))) => return wb.notify(Level::Info, UNLOCK_FIRST),
        _ => return wb.notify(Level::Info, NOT_HELLO),
    }
    let at = wb.pointer.unwrap_or(ferrum_gfx::Point::new(wb.m.px(40.0), wb.m.px(40.0)));
    let entries = change_entries(offered(wb));
    wb.open_context_menu(at, entries);
}

/// This window's entries (none in a guest window or while a switch runs).
pub fn entries(wb: &Workbench) -> Vec<MenuEntry> {
    match wb.agent.custom.vault.snap.as_deref() {
        Some(_) if wb.agent.custom.vault.switching || wb.agent.custom.vault.hello_waiting => Vec::new(),
        Some(s) if !guest(wb) => menu_entries(&s.vault, s.kind, offered(wb)),
        _ => Vec::new(),
    }
}

fn listed(wb: &Workbench, command: &str) -> bool {
    entries(wb).iter().any(|e| matches!(e, MenuEntry::Item { command: c, .. } if c == command))
}

type Action = fn(&mut Workbench, &mut Cx);
/// What runs once a Windows Hello Unlock opened the vault.
pub(super) type Then = Box<dyn FnOnce(&mut Workbench, &mut Cx)>;
/// What runs when it did not.
pub(super) type Abort = Box<dyn FnOnce(&mut Workbench)>;
/// An off waiting for the recovery key.
type WithKey = Box<dyn FnOnce(&mut Workbench, RecoveryKey)>;

#[allow(clippy::type_complexity)]
const COMMANDS: [(&str, &str, Action, fn(&Workbench) -> bool); 4] = [
    (CHANGE_COMMAND, CHANGE_TITLE, |wb, cx| unlock::after_load(wb, cx, change), |wb| super::protect::action(wb).is_some_and(|a| a.1 == CHANGE_COMMAND)),
    ("vault.requireWindowsHello", ON_TITLE, |wb, cx| unlock::after_load(wb, cx, require), |wb| listed(wb, "vault.requireWindowsHello")),
    ("vault.stopWindowsHello", OFF_TITLE, |wb, cx| unlock::after_load(wb, cx, stop), |wb| listed(wb, "vault.stopWindowsHello")),
    ("vault.unlockWithRecoveryKey", RECOVERY_TITLE, |wb, cx| unlock::after_load(wb, cx, |wb, _| ask_recovery(wb, RECOVERY_PROMPT, None)), |wb| listed(wb, "vault.unlockWithRecoveryKey")),
];

/// Register the commands (palette category "Vault"; a guest window refuses each).
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    for (id, title, f, when) in COMMANDS {
        wb.commands.register(
            Cmd::new(id, title, move |wb: &mut Workbench, cx: &mut Cx, _: &Value| {
                if guest(wb) {
                    wb.notify(Level::Info, unlock::GUEST);
                } else {
                    f(wb, cx);
                }
            })
            .category("Vault")
            .palette_when(when),
        );
    }
}

/// A command that changes the vault's protection was sent: the status row says so until it answers.
fn sent_switch(wb: &mut Workbench, id: u64) {
    if id != 0 {
        st(wb).switching = true;
        st(wb).hello_waiting = true;
    }
}

fn answered(wb: &mut Workbench) {
    st(wb).switching = false;
    st(wb).hello_waiting = false;
}

// --- turning it on ------------------------------------------------------------------------

fn require(wb: &mut Workbench, _cx: &mut Cx) {
    if st(wb).switching {
        return wb.notify(Level::Info, super::protect::SWITCHING);
    }
    let Some((state, kind)) = vault(wb) else { return };
    if let VaultState::Failed(why) = &state {
        let t = unlock::failed_sentence(wb, why);
        return wb.notify(Level::Error, &t);
    }
    if !offered(wb) {
        return wb.notify(Level::Info, NOT_OFFERED);
    }
    let again = match kind {
        Some(KeyKind::UserKey) if matches!(state, VaultState::Open) => true,
        Some(KeyKind::UserKey) => return wb.notify(Level::Info, ALREADY),
        Some(KeyKind::KeyStore | KeyKind::Passphrase) => false,
        None => return wb.notify(Level::Info, "Save a key first: the vault is made then."),
    };
    let passphrase = kind == Some(KeyKind::Passphrase);
    let (question, detail) = if again { (QUESTION_AGAIN, again_detail()) } else { (QUESTION_ON, on_detail(passphrase, known_idle(wb, &state))) };
    let m = Modal::new(question, &detail, &[CONTINUE, "Cancel"], 1, move |wb, _, i| {
        if i != 0 {
            return;
        }
        if passphrase {
            ask_current(wb, CURRENT_PROMPT);
        } else {
            new_recovery_key(wb, None);
        }
    });
    super::show_modal(wb, m);
}

/// The open vault's Lock When Idle (`Some(None)`: Never); None when it is not known (locked).
fn known_idle(wb: &Workbench, state: &VaultState) -> Option<Option<u32>> {
    matches!(state, VaultState::Open).then(|| wb.agent.custom.vault.snap.as_deref().and_then(|s| s.auto_lock))
}

/// When the vault will lock once Windows Hello is on: 15 minutes where Lock When Idle is Never
/// (always from Credential Manager, which does not use it), else the passphrase vault's time.
/// `known`: the open vault's time (`Some(None)`: Never); None: not known (a locked vault).
pub fn idle_sentence(passphrase: bool, known: Option<Option<u32>>) -> String {
    match (passphrase, known) {
        (true, None) => IDLE_UNKNOWN.to_string(),
        (true, Some(Some(m))) => format!("The vault keeps locking after {m} minutes without use."),
        _ => IDLE_SET.to_string(),
    }
}

/// What turning it on does and does not protect, and when the vault will lock.
pub fn on_detail(passphrase: bool, known: Option<Option<u32>>) -> String {
    let from = if passphrase { "The vault will stop asking for your passphrase." } else { "The vault's key is removed from Windows Credential Manager." };
    let idle = idle_sentence(passphrase, known);
    format!(
        "{from} Each Unlock asks for your Windows Hello PIN, face or fingerprint, and other programs running as you cannot open the vault while it is locked or Ferrum is closed. This does not protect the keys while the vault is unlocked: they are in Ferrum's memory. {idle} Next you get a recovery key: if Windows Hello stops working (a PIN reset, a new computer), it is the only way to open the vault. Your saved keys are kept."
    )
}

fn again_detail() -> String {
    "Ferrum makes a new Windows Hello key and a new recovery key. The old recovery key will no longer open the vault. Your saved keys are kept.".to_string()
}

/// The current passphrase of a passphrase vault (checked again by the service).
fn ask_current(wb: &mut Workbench, message: &str) {
    unlock::prompt(wb, Asking::HelloCurrent, message, None, None, None, |wb, _, current| new_recovery_key(wb, Some(current)));
}

/// A new recovery key, shown once.
fn new_recovery_key(wb: &mut Workbench, current: Option<SecretValue>) {
    match RecoveryKey::generate() {
        Ok(rk) => show_recovery_key(wb, rk, current),
        Err(e) => wb.notify(Level::Error, &format!("A recovery key could not be made: {e}")),
    }
}

/// The recovery key's dialog: I Saved It (then its last group is typed), Copy, Cancel.
fn show_recovery_key(wb: &mut Workbench, rk: RecoveryKey, current: Option<SecretValue>) {
    let shown = rk.display();
    let detail = format!(
        "{}\n\nWrite it down, or keep it in a password manager. If Windows Hello stops working (a PIN reset, a new computer), this key is the only way to open the vault. Ferrum does not keep it and will not show it again.",
        *shown
    );
    let m = Modal::new(QUESTION_KEY, &detail, &[SAVED, COPY, "Cancel"], 2, move |wb, cx, i| match i {
        0 => confirm_recovery_key(wb, rk, current),
        1 => {
            cx.clipboard_set(rk.display().to_string());
            wb.notify(Level::Info, "The recovery key was copied. Paste it into your password manager, then clear the clipboard.");
            show_recovery_key(wb, rk, current);
        }
        _ => {}
    });
    super::show_modal(wb, m);
}

/// The last group typed back; a mismatch shows the key again.
fn confirm_recovery_key(wb: &mut Workbench, rk: RecoveryKey, current: Option<SecretValue>) {
    unlock::prompt(wb, Asking::RecoveryConfirm, CONFIRM_PROMPT, None, None, None, move |wb, _, typed| {
        if !rk.confirms(typed.expose()) {
            drop(typed);
            wb.notify(Level::Warning, NO_MATCH);
            return show_recovery_key(wb, rk, current);
        }
        drop(typed);
        let id = send(wb, Command::RequireUserKey { recovery: rk, current }, |wb, _, r| on_answer(wb, r));
        sent_switch(wb, id);
    });
}

fn on_answer(wb: &mut Workbench, r: Result<Outcome, Failure>) {
    answered(wb);
    match r {
        Ok(_) => match wb.agent.custom.vault.snap.as_deref().and_then(|s| s.key_leftover.clone()) {
            Some(why) => wb.notify(Level::Warning, &super::protect::on_leftover("Windows Credential Manager", &why).replace("needs your passphrase", "unlocks with Windows Hello")),
            None => wb.notify(Level::Info, ON_DONE),
        },
        Err(f) if f.code == FailureCode::Reopen => wb.notify(Level::Warning, ON_REOPEN),
        Err(f) if f.code == FailureCode::WrongPassphrase => ask_current(wb, unlock::WRONG),
        Err(f) if f.code == FailureCode::UserKey => wb.notify(Level::Warning, &f.message),
        Err(f) => fail(wb, &f),
    }
}

// --- unlock --------------------------------------------------------------------------------

/// The Unlock of a locked Windows Hello vault (from `unlock::need`): Windows asks; `then` runs
/// once it is open, `abort` otherwise (a cancel, a lost key: said once).
pub(super) fn unlock(wb: &mut Workbench, cx: &mut Cx, then: Then, abort: Abort) {
    let _ = cx;
    if !offered(wb) {
        wb.notify(Level::Info, ferrum_vault::service::HELLO_NOT_OFFERED);
        return abort(wb);
    }
    let id = send(wb, Command::UnlockWithUserKey, move |wb, cx, r| {
        st(wb).hello_waiting = false;
        match r {
            Ok(_) => then(wb, cx),
            Err(f) => {
                let lost = f.code == FailureCode::UserKey && (f.message == ferrum_vault::service::HELLO_KEY_GONE || f.message == ferrum_vault::service::HELLO_DID_NOT_OPEN);
                if lost {
                    wb.notify(Level::Error, &f.message);
                } else if f.code == FailureCode::UserKey {
                    wb.notify(Level::Info, &f.message);
                } else {
                    fail(wb, &f);
                }
                abort(wb);
            }
        }
    });
    if id != 0 {
        st(wb).hello_waiting = true;
    }
}

/// Unlock with Recovery Key...: the key typed or pasted (a secret prompt), then
/// `RecoverWithRecoveryKey`; a wrong one asks again. `then`: an off waiting for it.
fn ask_recovery(wb: &mut Workbench, message: &str, then: Option<WithKey>) {
    match vault(wb) {
        Some((_, Some(KeyKind::UserKey))) => {}
        Some(_) => return wb.notify(Level::Info, NOT_HELLO),
        None => return,
    }
    unlock::prompt(wb, Asking::RecoveryKey, message, Some(check_recovery), None, None, move |wb, _, typed| {
        let Ok(key) = RecoveryKey::parse(typed.expose()) else { return };
        drop(typed);
        if let Some(then) = then {
            return then(wb, key);
        }
        send(wb, Command::RecoverWithRecoveryKey { key }, |wb, _, r| match r {
            Ok(_) => {}
            Err(f) if f.message == ferrum_vault::service::WRONG_RECOVERY_KEY => ask_recovery(wb, ferrum_vault::service::WRONG_RECOVERY_KEY, None),
            Err(f) => fail(wb, &f),
        });
    });
}

// --- turning it off ------------------------------------------------------------------------

fn stop(wb: &mut Workbench, _cx: &mut Cx) {
    if st(wb).switching {
        return wb.notify(Level::Info, super::protect::SWITCHING);
    }
    match vault(wb) {
        Some((VaultState::Open, Some(KeyKind::UserKey))) => {}
        Some((_, Some(KeyKind::UserKey))) => return wb.notify(Level::Info, UNLOCK_FIRST),
        Some(_) => return wb.notify(Level::Info, NOT_HELLO),
        None => return,
    }
    let store = super::protect::offered(wb);
    let detail = if store {
        "Choose how the vault unlocks instead. A passphrase keeps other programs out while the vault is locked; with Credential Manager, any program running as you can read the vault's key without asking. Windows Hello asks once more to confirm. Your saved keys are kept."
    } else {
        "The vault will need a passphrase instead. Windows Hello asks once more to confirm. Your saved keys are kept."
    };
    let buttons: &[&str] = if store { &[TO_PASSPHRASE, TO_STORE, "Cancel"] } else { &[TO_PASSPHRASE, "Cancel"] };
    let cancel = buttons.len() - 1;
    let m = Modal::new(QUESTION_OFF, detail, buttons, cancel, move |wb, _, i| match (i, store) {
        (0, _) => unlock::ask_new_twice(wb, None, None, |wb, new| send_off(wb, Some(new), None)),
        (1, true) => send_off(wb, None, None),
        _ => {}
    });
    let m = if store { m.irreversible(1) } else { m };
    super::show_modal(wb, m);
}

/// `StopRequiringUserKey`; a Windows Hello key that is gone asks for the recovery key instead.
fn send_off(wb: &mut Workbench, passphrase: Option<SecretValue>, recovery: Option<RecoveryKey>) {
    let to_passphrase = passphrase.is_some();
    // kept for a retry with the recovery key (the passphrase goes into this command only)
    let retry: Option<SecretValue> = passphrase.as_ref().map(|p| SecretValue::from_str_copy(p.expose()));
    let with_recovery = recovery.is_some();
    let id = send(wb, Command::StopRequiringUserKey { passphrase, recovery }, move |wb, _, r| {
        answered(wb);
        match r {
            Ok(_) => wb.notify(Level::Info, if to_passphrase { OFF_PASSPHRASE_DONE } else { OFF_STORE_DONE }),
            Err(f) if f.code == FailureCode::UserKey && !with_recovery && f.message != "Windows Hello was cancelled. Nothing changed." => {
                wb.notify(Level::Warning, &f.message);
                ask_recovery(wb, RECOVERY_PROMPT, Some(Box::new(move |wb, key| send_off(wb, retry, Some(key)))));
            }
            Err(f) if f.message == ferrum_vault::service::WRONG_RECOVERY_KEY => wb.notify(Level::Error, &f.message),
            Err(f) if f.code == FailureCode::UserKey => wb.notify(Level::Info, &f.message),
            Err(f) if f.code == FailureCode::Reopen => wb.notify(Level::Warning, &f.message),
            Err(f) => fail(wb, &f),
        }
    });
    sent_switch(wb, id);
}

/// `/vault/hello`: offered, the status row, the entries. Never a key.
pub fn dump(wb: &Workbench) -> Value {
    json!({
        "offered": offered(wb),
        "waiting": wb.agent.custom.vault.hello_waiting,
        "status": status(wb),
        "entries": entries(wb).iter().filter_map(|e| match e { MenuEntry::Item { label, .. } => Some(label.clone()), _ => None }).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(v: &[MenuEntry]) -> Vec<String> {
        v.iter().filter_map(|e| match e { MenuEntry::Item { label, .. } => Some(label.clone()), _ => None }).collect()
    }

    #[test]
    fn the_entries_follow_the_form() {
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::KeyStore), true)), [ON_TITLE]);
        assert_eq!(labels(&menu_entries(&VaultState::Locked, Some(KeyKind::Passphrase), true)), [ON_TITLE]);
        assert!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::KeyStore), false)).is_empty(), "not offered");
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::UserKey), true)), [AGAIN_TITLE, OFF_TITLE, super::super::protect::LOCK_IDLE_TITLE]);
        assert_eq!(labels(&menu_entries(&VaultState::Open, Some(KeyKind::UserKey), false)), [OFF_TITLE, super::super::protect::LOCK_IDLE_TITLE]);
        assert_eq!(labels(&menu_entries(&VaultState::Locked, Some(KeyKind::UserKey), true)), [RECOVERY_TITLE]);
        assert!(labels(&menu_entries(&VaultState::Failed("x".into()), Some(KeyKind::UserKey), true)).is_empty());
    }

    /// The Protection row's Change...: Stop Using, Set Up Again (where offered), Lock When Idle.
    #[test]
    fn change_offers_stop_again_and_lock_when_idle() {
        assert_eq!(labels(&change_entries(true)), [OFF_TITLE, AGAIN_TITLE, super::super::protect::LOCK_IDLE_TITLE]);
        assert_eq!(labels(&change_entries(false)), [OFF_TITLE, super::super::protect::LOCK_IDLE_TITLE]);
        let cmds: Vec<String> = change_entries(true).iter().filter_map(|e| match e { MenuEntry::Item { command, .. } => Some(command.clone()), _ => None }).collect();
        assert_eq!(cmds, ["vault.stopWindowsHello", "vault.requireWindowsHello", "vault.lockWhenIdle"]);
        assert_eq!(COMMANDS[0].0, CHANGE_COMMAND);
    }

    /// The confirmation says when the vault will lock: 15 minutes where Lock When Idle is Never
    /// (and from Credential Manager, which does not use it), else the time kept.
    #[test]
    fn the_confirmation_says_lock_when_idle() {
        const SET: &str = "The vault locks after 15 minutes without use; change it with Lock When Idle.";
        assert_eq!(idle_sentence(false, Some(None)), SET);
        assert_eq!(idle_sentence(true, Some(None)), SET);
        assert_eq!(idle_sentence(true, Some(Some(5))), "The vault keeps locking after 5 minutes without use.");
        assert_eq!(idle_sentence(true, Some(Some(60))), "The vault keeps locking after 60 minutes without use.");
        assert_eq!(idle_sentence(true, Some(Some(15))), "The vault keeps locking after 15 minutes without use.");
        // a locked passphrase vault: its time is not known yet
        assert_eq!(idle_sentence(true, None), IDLE_UNKNOWN);
        assert!(on_detail(false, Some(None)).contains(SET));
        assert!(on_detail(true, Some(Some(5))).contains("The vault keeps locking after 5 minutes without use."));
        assert!(on_detail(true, Some(Some(5))).ends_with("Your saved keys are kept."));
        assert!(!again_detail().contains("minutes"), "Set Up Again keeps the time");
    }

    #[test]
    fn the_status_says_windows_hello_and_a_software_key() {
        assert_eq!(status_sentence(Some(KeyKind::UserKey), Some(Hardware::Tpm)).as_deref(), Some(STATUS));
        assert_eq!(status_sentence(Some(KeyKind::UserKey), None).as_deref(), Some(STATUS));
        assert!(status_sentence(Some(KeyKind::UserKey), Some(Hardware::Software)).unwrap().contains("software"));
        assert_eq!(status_sentence(Some(KeyKind::Passphrase), None), None);
    }

    #[test]
    fn the_recovery_check_catches_typos() {
        let k = RecoveryKey::generate().unwrap();
        assert!(check_recovery(&k.display()).is_ok());
        assert!(check_recovery("ABCD").is_err());
    }
}
