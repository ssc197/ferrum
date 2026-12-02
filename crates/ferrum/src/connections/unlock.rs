//! The vault prompts (set, unlock, change the passphrase, start a new vault) and their
//! state; dumped as `/connections/unlock`.
//!
//! * [`with_vault`] is the one way an action that needs an open vault waits for it: at once
//!   when the vault is open (or kept by the system keyring, which the service opens or
//!   creates silently), after Unlock or Set Passphrase otherwise. A cancelled prompt or a
//!   vault that does not open never runs the action; one notification says why.
//! * Passphrases go from the secret prompt straight into a [`Command`] (as `SecretValue`,
//!   wiped on drop); Argon2 runs on the service thread. Nothing here keeps one: only the
//!   prompt that is open (`asking`) is remembered, never a value or its length.
//! * A vault prompt waiting for an action is never dropped unseen: Escape, or another quick
//!   input taking its place (another action's prompt, the command palette, ...; see
//!   `quick_input::show`), runs its cancel hook, which says "The vault is locked." once
//!   for that action. A second action does not join the first one's prompt: it gets its own.
//! * A guest (collaboration) window has no Connections actions: the commands refuse, the
//!   banner is empty.

use super::tree::{CKind, CRow, CState};
use super::{fail, send, st};
use crate::modal::Modal;
use crate::notify::Level;
use crate::quick_input::{QuickMode, open_secret_prompt};
use crate::workbench::Workbench;
use ferrum_connections::keystore::Setup;
use ferrum_connections::secret::{SecretValue, check_secret_value};
use ferrum_connections::service::{Command, FailureCode, VaultState};
use ferrum_connections::vault::KeyKind;
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::rc::Rc;

/// What runs once the vault can be used.
type Then = Box<dyn FnOnce(&mut Workbench, &mut Cx)>;

/// A vault command's body (run only outside a guest window).
type Action = fn(&mut Workbench, &mut Cx);

/// The secret step that is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asking {
    /// A new passphrase (Set Passphrase, or the new one of Change Passphrase).
    Set,
    /// The new passphrase again.
    Repeat,
    Unlock,
    /// Change Passphrase: the current one.
    Old,
}

impl Asking {
    fn name(self) -> &'static str {
        match self {
            Asking::Set => "set",
            Asking::Repeat => "repeat",
            Asking::Unlock => "unlock",
            Asking::Old => "old",
        }
    }
}

/// The unlock UI's state (the prompt in flight, the test-only counter).
#[derive(Default)]
pub struct UnlockUi {
    /// The secret step this file opened (read only while a secret prompt is open).
    pub asking: Option<Asking>,
    /// `connections.test.needVault`: how many times [`with_vault`] ran its action.
    pub test_ok: u64,
}

pub const NO_KEYRING_BANNER: &str = "No system keyring was found. Protect the vault with a passphrase";
pub const SET_LINK: &str = "Set Passphrase...";
pub const LOCKED: &str = "The vault is locked.";
pub const UNLOCK_LINK: &str = "Unlock...";
pub const OPEN_FOLDER_LINK: &str = "Open Folder";
pub const START_NEW_LINK: &str = "Start a New Vault...";
const SET_QUESTION: &str = "Protect the vault with a passphrase?";
const NEW_PROMPT: &str = "New vault passphrase (at least 12 characters)";
const REPEAT_PROMPT: &str = "Type the passphrase again";
const UNLOCK_PROMPT: &str = "Vault passphrase";
const OLD_PROMPT: &str = "Current vault passphrase";
const WRONG: &str = "That passphrase does not open the vault. Try again.";
const MISMATCH: &str = "The passphrases do not match.";
const KEYRING_VAULT: &str = "The vault's key is in the system keyring; it has no passphrase.";
/// A cancelled Set Passphrase inside [`with_vault`].
const NOT_SET: &str = "The vault has no passphrase yet.";
const SET_ALREADY: &str = "The vault is set up already.";
pub const GUEST: &str = "Connections are only available to the host.";
const START_NEW_OPEN: &str = "The vault is open; lock it first or change its passphrase.";
const START_NEW_NONE: &str = "There is no vault to replace.";
/// Characters a new passphrase needs at least.
const MIN_CHARS: usize = 12;

fn failed_text(why: &str) -> String {
    format!("The vault could not be opened: {why}")
}

/// A collaboration guest window (no Connections actions there).
fn guest(wb: &Workbench) -> bool {
    wb.collab.guest.is_some() || wb.host.is_collab()
}

/// The vault part of the last snapshot: its state and kind.
fn vault(wb: &Workbench) -> Option<(VaultState, Option<KeyKind>)> {
    wb.agent.custom.connections.snap.as_ref().map(|s| (s.vault.clone(), s.kind))
}

/// Register the vault commands (palette category "Connections").
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    let host_only = |f: Action| {
        move |wb: &mut Workbench, cx: &mut Cx, _: &Value| {
            if guest(wb) {
                wb.notify(Level::Info, GUEST);
            } else {
                f(wb, cx);
            }
        }
    };
    let cmds: [(&str, &str, Action); 6] = [
        ("connections.setPassphrase", "Set Vault Passphrase...", |wb, cx| after_load(wb, cx, set_passphrase)),
        ("connections.unlock", "Unlock Vault...", |wb, cx| after_load(wb, cx, |wb, cx| need(wb, cx, None))),
        ("connections.lockVault", "Lock Vault", |wb, _| lock(wb)),
        ("connections.changePassphrase", "Change Vault Passphrase...", |wb, cx| after_load(wb, cx, change_passphrase)),
        ("connections.startNewVault", "Start a New Vault...", |wb, cx| after_load(wb, cx, start_new_vault)),
        ("connections.openVaultFolder", "Open Vault Folder", |wb, _| open_vault_folder(wb)),
    ];
    for (id, title, f) in cmds {
        wb.commands.register(Cmd::new(id, title, host_only(f)).category("Connections"));
    }
    // scripted tests: an action that needs the vault; counts the times it ran
    wb.commands.register(
        Cmd::new("connections.test.needVault", "Test Need Vault", |wb, cx, _| {
            with_vault(wb, cx, |wb, _| st(wb).unlock.test_ok += 1);
        })
        .test_only(),
    );
}

/// Run `then` once the vault can be used. Open, or a key-store vault: now. A locked passphrase vault: after a successful unlock.
/// No vault and no key store: after Set Passphrase. A failed vault, or a cancelled prompt: never; one notification says why.
pub fn with_vault(wb: &mut Workbench, cx: &mut Cx, then: impl FnOnce(&mut Workbench, &mut Cx) + 'static) {
    if guest(wb) {
        wb.notify(Level::Info, GUEST);
        return;
    }
    let then: Then = Box::new(then);
    after_load(wb, cx, move |wb, cx| need(wb, cx, Some(then)));
}

/// Run `f` once a snapshot is here (now, or after a `Load`; a failed one is shown by
/// [`fail`] and runs nothing).
fn after_load(wb: &mut Workbench, cx: &mut Cx, f: impl FnOnce(&mut Workbench, &mut Cx) + 'static) {
    if vault(wb).is_some() {
        f(wb, cx);
        return;
    }
    send(wb, Command::Load, move |wb, cx, r| {
        st(wb).loaded = true;
        match r {
            Ok(_) if vault(wb).is_some() => f(wb, cx),
            Ok(_) => {}
            Err(e) => fail(wb, &e),
        }
    });
}

/// Bring the vault to a usable state, then run `then` (with `then`, a cancelled prompt says
/// so; without it, as from the Unlock command, a cancel is silent).
fn need(wb: &mut Workbench, cx: &mut Cx, then: Option<Then>) {
    let Some((state, kind)) = vault(wb) else { return };
    match state {
        VaultState::Locked if kind == Some(KeyKind::Passphrase) => ask_unlock(wb, then, UNLOCK_PROMPT),
        VaultState::None { setup: Setup::Passphrase { why } } => ask_set(wb, &why, then),
        VaultState::Failed(why) => wb.notify(Level::Error, &failed_text(&why)),
        // open; or kept by the system keyring, which the service opens (or creates) itself
        VaultState::Open | VaultState::Locked | VaultState::None { setup: Setup::KeyStore } => {
            if let Some(then) = then {
                then(wb, cx);
            }
        }
    }
}

/// A secret step: `asking` is set while it is open; Escape clears it and shows `on_cancel`.
fn prompt(
    wb: &mut Workbench,
    asking: Asking,
    message: &str,
    check: Option<crate::quick_input::SecretCheck>,
    on_cancel: Option<&'static str>,
    on_accept: impl FnOnce(&mut Workbench, &mut Cx, SecretValue) + 'static,
) {
    open_secret_prompt(wb, message, check, move |wb, cx, v| {
        st(wb).unlock.asking = None;
        on_accept(wb, cx, v);
    });
    st(wb).unlock.asking = Some(asking);
    if let Some(q) = wb.quick.as_mut() {
        q.hooks.on_cancel = Some(Rc::new(move |wb: &mut Workbench| {
            st(wb).unlock.asking = None;
            if let Some(n) = on_cancel {
                wb.notify(Level::Info, n);
            }
        }));
    }
}

/// A new passphrase: at least 12 characters, and a value the vault can keep.
fn check_new(s: &str) -> Result<(), String> {
    if s.chars().count() < MIN_CHARS {
        return Err(format!("The passphrase needs at least {MIN_CHARS} characters."));
    }
    check_secret_value(s).map_err(|e| format!("The passphrase is {e}."))
}

/// Ask for a new passphrase twice; a mismatch says so and asks again from the first.
fn ask_new_twice(wb: &mut Workbench, on_cancel: Option<&'static str>, done: impl FnOnce(&mut Workbench, SecretValue) + 'static) {
    prompt(wb, Asking::Set, NEW_PROMPT, Some(check_new), on_cancel, move |wb, _, first| {
        prompt(wb, Asking::Repeat, REPEAT_PROMPT, None, on_cancel, move |wb, _, again| {
            if first.ct_eq(&again) {
                drop(again);
                done(wb, first);
            } else {
                drop((first, again));
                wb.notify(Level::Warning, MISMATCH);
                ask_new_twice(wb, on_cancel, done);
            }
        });
    });
}

// --- set ------------------------------------------------------------------------------

fn set_passphrase(wb: &mut Workbench, _cx: &mut Cx) {
    match vault(wb) {
        Some((VaultState::None { setup: Setup::Passphrase { why } }, _)) => ask_set(wb, &why, None),
        Some((VaultState::None { setup: Setup::KeyStore }, _)) => wb.notify(Level::Info, KEYRING_VAULT),
        Some((VaultState::Failed(why), _)) => wb.notify(Level::Error, &failed_text(&why)),
        Some(_) => wb.notify(Level::Info, SET_ALREADY),
        None => {}
    }
}

/// The Set Passphrase dialog, then the new passphrase twice, then `SetPassphrase`.
fn ask_set(wb: &mut Workbench, why: &str, then: Option<Then>) {
    let detail = format!(
        "No system keyring was found ({why}). Ferrum asks for the passphrase once each time it runs. A lost passphrase cannot be recovered: the keys are gone and you start a new vault."
    );
    let on_cancel = then.is_some().then_some(NOT_SET);
    wb.show_modal(Modal::new(SET_QUESTION, &detail, &[SET_LINK, "Cancel"], 1, move |wb, _, i| {
        if i != 0 {
            if let Some(n) = on_cancel {
                wb.notify(Level::Info, n);
            }
            return;
        }
        ask_new_twice(wb, on_cancel, move |wb, new| {
            send(wb, Command::SetPassphrase { new }, move |wb, cx, r| match r {
                Ok(_) => {
                    if let Some(then) = then {
                        then(wb, cx);
                    }
                }
                Err(f) => fail(wb, &f),
            });
        });
    }));
}

// --- unlock, lock ---------------------------------------------------------------------

/// The passphrase prompt; a wrong one asks again with [`WRONG`].
fn ask_unlock(wb: &mut Workbench, then: Option<Then>, message: &str) {
    let on_cancel = then.is_some().then_some(LOCKED);
    prompt(wb, Asking::Unlock, message, None, on_cancel, move |wb, _, passphrase| {
        send(wb, Command::Unlock { passphrase }, move |wb, cx, r| match r {
            Ok(_) => {
                if let Some(then) = then {
                    then(wb, cx);
                }
            }
            Err(f) if f.code == FailureCode::WrongPassphrase => ask_unlock(wb, then, WRONG),
            Err(f) => fail(wb, &f),
        });
    });
}

fn lock(wb: &mut Workbench) {
    if matches!(vault(wb), Some((VaultState::Open, _))) {
        send(wb, Command::Lock, |wb, _, r| {
            if let Err(f) = r {
                fail(wb, &f);
            }
        });
    }
}

// --- change ---------------------------------------------------------------------------

fn change_passphrase(wb: &mut Workbench, cx: &mut Cx) {
    match vault(wb) {
        Some((VaultState::Failed(why), _)) => wb.notify(Level::Error, &failed_text(&why)),
        Some((VaultState::None { .. }, _)) => set_passphrase(wb, cx),
        Some((_, Some(KeyKind::KeyStore))) => wb.notify(Level::Info, KEYRING_VAULT),
        Some((_, Some(KeyKind::Passphrase))) => ask_change(wb, OLD_PROMPT),
        Some((_, None)) | None => {}
    }
}

/// The current passphrase, then the new one twice, then `ChangePassphrase`; a wrong current
/// one starts again.
fn ask_change(wb: &mut Workbench, message: &str) {
    prompt(wb, Asking::Old, message, None, None, move |wb, _, old| {
        ask_new_twice(wb, None, move |wb, new| {
            send(wb, Command::ChangePassphrase { old, new }, |wb, _, r| match r {
                Ok(_) => {}
                Err(f) if f.code == FailureCode::WrongPassphrase => ask_change(wb, WRONG),
                Err(f) => fail(wb, &f),
            });
        });
    });
}

// --- a damaged vault ------------------------------------------------------------------

/// Start a New Vault...: for a vault that does not open, or a locked one whose passphrase
/// is lost. An open vault is refused (lock it, or change its passphrase); with no vault
/// there is nothing to replace.
fn start_new_vault(wb: &mut Workbench, _cx: &mut Cx) {
    match vault(wb) {
        Some((VaultState::Open, _)) => return wb.notify(Level::Info, START_NEW_OPEN),
        Some((VaultState::None { .. }, _)) => return wb.notify(Level::Info, START_NEW_NONE),
        Some(_) => {}
        None => return,
    }
    // (`Vault::start_new` adds "-2", "-3", ... when that name is taken)
    let detail = format!(
        "The current vault file is kept beside the new one as vault.bin.damaged-{} (a number is added if that name is taken). Every stored key must be entered again.",
        ferrum_connections::today_utc()
    );
    let m = Modal::new("Start a new vault?", &detail, &["Start a New Vault", "Cancel"], 1, |wb, _, i| {
        if i == 0 {
            send(wb, Command::StartNewVault, |wb, _, r| {
                if let Err(f) = r {
                    fail(wb, &f);
                }
            });
        }
    })
    .irreversible(0);
    wb.show_modal(m);
}

fn open_vault_folder(wb: &mut Workbench) {
    let dir = ferrum_workspace::settings::config_dir().join("connections");
    if let Err(e) = ferrum_platform::open::open_folder(&dir) {
        wb.notify(Level::Error, &format!("Could not open file manager: {e}"));
    }
}

// --- the banner, the dump ---------------------------------------------------------------

fn banner_row(text: String) -> CRow {
    row(CKind::Banner, "banner".into(), text, None)
}

fn link(label: &str, command: &'static str) -> CRow {
    row(CKind::Link, format!("link:{command}"), label.into(), Some((command, Value::Null)))
}

fn row(kind: CKind, key: String, label: String, command: Option<(&'static str, Value)>) -> CRow {
    CRow { kind, key, indent: 0, label, text: String::new(), state: CState::None, count: None, expanded: None, on: None, command }
}

/// The rows above the tree for the vault's state: no keyring and no vault, a locked
/// passphrase vault, a vault that does not open. None otherwise (and none in a guest window).
pub fn banner(wb: &Workbench) -> Vec<CRow> {
    if guest(wb) {
        return Vec::new();
    }
    match vault(wb) {
        Some((VaultState::None { setup: Setup::Passphrase { .. } }, _)) => {
            vec![banner_row(NO_KEYRING_BANNER.into()), link(SET_LINK, "connections.setPassphrase")]
        }
        Some((VaultState::Locked, Some(KeyKind::Passphrase))) => vec![banner_row(LOCKED.into()), link(UNLOCK_LINK, "connections.unlock")],
        Some((VaultState::Failed(why), _)) => vec![
            banner_row(failed_text(&why)),
            link(OPEN_FOLDER_LINK, "connections.openVaultFolder"),
            link(START_NEW_LINK, "connections.startNewVault"),
        ],
        _ => Vec::new(),
    }
}

/// `/connections/unlock`: the secret step that is open, the banner's labels, the test
/// counter. Never a passphrase, nor its length.
pub fn dump(wb: &Workbench) -> Value {
    let secret_open = wb.quick.as_ref().is_some_and(|q| matches!(q.mode, QuickMode::Secret { .. }));
    let asking = wb.agent.custom.connections.unlock.asking.filter(|_| secret_open);
    json!({
        "asking": asking.map(Asking::name),
        "banner": banner(wb).iter().map(|r| r.label.clone()).collect::<Vec<_>>(),
        "testOk": wb.agent.custom.connections.unlock.test_ok,
    })
}
