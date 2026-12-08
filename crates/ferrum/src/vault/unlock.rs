//! The vault prompts (set, unlock, change the passphrase, start over) and their
//! state; dumped as `/vault/unlock`.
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
//! * A guest (collaboration) window has no Vault actions: the commands refuse, the
//!   banner is empty.

use super::tree::{CKind, CRow, CState};
use super::{fail, send, st};
use crate::modal::Modal;
use crate::notify::Level;
use crate::quick_input::QuickMode;
use crate::workbench::Workbench;
use ferrum_vault::keystore::Setup;
use ferrum_vault::secret::{SecretValue, check_secret_value};
use ferrum_vault::service::{Command, FailureCode, VaultState};
use ferrum_vault::vault_file::KeyKind;
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// What runs once the vault can be used.
type Then = Box<dyn FnOnce(&mut Workbench, &mut Cx)>;
/// What runs when it never will.
type Abort = Box<dyn FnOnce(&mut Workbench)>;

/// An action waiting for the vault: exactly one of its two halves runs, once. Every copy
/// (the prompt's accept and cancel, a retry after a wrong passphrase, a reply) shares it.
#[derive(Clone)]
pub(super) struct Job(Rc<RefCell<Option<(Then, Abort)>>>);

impl Job {
    fn new(then: Then, abort: Abort) -> Job {
        Job(Rc::new(RefCell::new(Some((then, abort)))))
    }

    /// The vault can be used: run the action (once; nothing after an abort).
    fn run(&self, wb: &mut Workbench, cx: &mut Cx) {
        let j = self.0.borrow_mut().take();
        if let Some((then, _)) = j {
            then(wb, cx);
        }
    }

    /// The action will never run: its `on_abort` (once; nothing after a run).
    fn abort(&self, wb: &mut Workbench) {
        let j = self.0.borrow_mut().take();
        if let Some((_, abort)) = j {
            abort(wb);
        }
    }
}

fn abort(job: &Option<Job>, wb: &mut Workbench) {
    if let Some(j) = job {
        j.abort(wb);
    }
}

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
    /// `vault.test.needOpen`: how many times [`with_vault`] ran its action.
    pub test_ok: u64,
    /// `vault.test.needOpen`: how many times it was aborted instead.
    pub test_aborted: u64,
}

pub const NO_KEYRING_BANNER: &str = "No system keyring was found. Protect the vault with a passphrase";
pub const SET_LINK: &str = "Set Passphrase...";
pub const LOCKED: &str = "The vault is locked.";
pub const UNLOCK_LINK: &str = "Unlock...";
pub const OPEN_FOLDER_LINK: &str = "Open Folder";
pub const START_OVER_LINK: &str = "Start Over...";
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
pub const GUEST: &str = "The vault is only available to the host.";
const START_OVER_OPEN: &str = "The vault is open; lock it first or change its passphrase.";
const START_OVER_NONE: &str = "The vault is not set up yet; there is nothing to replace.";
/// Characters a new passphrase needs at least.
const MIN_CHARS: usize = 12;

/// What Lock does not protect on Windows with the vault's key in Credential Manager
/// said where the lock state is described, for that vault only. A
pub const LOCK_NOTE: &str = "Lock stops Ferrum's agents and commands from using the keys. It does not protect them from other programs running as you: Windows Credential Manager gives them the vault's key without asking. A passphrase option is planned.";

/// [`LOCK_NOTE`] for a vault of `kind` on Windows (`windows`), else none.
pub fn lock_note(kind: Option<KeyKind>, windows: bool) -> Option<&'static str> {
    (windows && kind == Some(KeyKind::KeyStore)).then_some(LOCK_NOTE)
}

fn failed_text(why: &str) -> String {
    format!("The vault could not be opened: {why}")
}

/// A collaboration guest window (no Vault actions there).
pub(super) fn guest(wb: &Workbench) -> bool {
    wb.collab.guest.is_some() || wb.host.is_collab()
}

/// The vault part of the last snapshot: its state and kind.
pub(super) fn vault(wb: &Workbench) -> Option<(VaultState, Option<KeyKind>)> {
    wb.agent.custom.vault.snap.as_ref().map(|s| (s.vault.clone(), s.kind))
}

/// Register the vault commands (palette category "Vault").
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
        ("vault.setPassphrase", "Set Passphrase...", |wb, cx| after_load(wb, cx, set_passphrase)),
        ("vault.unlock", "Unlock...", |wb, cx| after_load(wb, cx, |wb, cx| need(wb, cx, None))),
        ("vault.lock", "Lock", |wb, _| lock(wb)),
        ("vault.changePassphrase", "Change Passphrase...", |wb, cx| after_load(wb, cx, change_passphrase)),
        ("vault.startOver", "Start Over...", |wb, cx| after_load(wb, cx, start_over)),
        ("vault.openFolder", "Open Folder", |wb, _| open_folder(wb)),
    ];
    for (id, title, f) in cmds {
        wb.commands.register(Cmd::new(id, title, host_only(f)).category("Vault"));
    }
    // scripted tests: an action that needs the vault; counts the times it ran
    wb.commands.register(
        Cmd::new("vault.test.needOpen", "Test Need Open Vault", |wb, cx, _| {
            with_vault_or(wb, cx, |wb, _| st(wb).unlock.test_ok += 1, |wb| st(wb).unlock.test_aborted += 1);
        })
        .test_only(),
    );
}

/// Run `then` once the vault can be used. Open, or a key-store vault: now. A locked passphrase vault: after a successful unlock.
/// No vault and no key store: after Set Passphrase. A failed vault, or a cancelled prompt: never; one notification says why.
pub fn with_vault(wb: &mut Workbench, cx: &mut Cx, then: impl FnOnce(&mut Workbench, &mut Cx) + 'static) {
    with_vault_or(wb, cx, then, |_| {});
}

/// [`with_vault`], and `on_abort` runs exactly once on every way `then` never will: a
/// guest window, a `Load` that fails (or brings no vault), a failed or damaged vault,
/// Escape on any vault prompt (the retry after a wrong passphrase too) or a prompt replaced
/// by another quick input, Cancel on the Set Passphrase dialog, Escape on either new
/// passphrase prompt, an unlock or set that fails, the service stopping.
pub fn with_vault_or(wb: &mut Workbench, cx: &mut Cx, then: impl FnOnce(&mut Workbench, &mut Cx) + 'static, on_abort: impl FnOnce(&mut Workbench) + 'static) {
    let job = Job::new(Box::new(then), Box::new(on_abort));
    if guest(wb) {
        wb.notify(Level::Info, GUEST);
        return job.abort(wb);
    }
    if vault(wb).is_some() {
        return need(wb, cx, Some(job));
    }
    send(wb, Command::Load, move |wb, cx, r| {
        st(wb).loaded = true;
        match r {
            Ok(_) if vault(wb).is_some() => need(wb, cx, Some(job)),
            Ok(_) => job.abort(wb),
            Err(e) => {
                fail(wb, &e);
                job.abort(wb);
            }
        }
    });
}

/// Run `f` once a snapshot is here (now, or after a `Load`; a failed one is shown by
/// [`fail`] and runs nothing).
pub(super) fn after_load(wb: &mut Workbench, cx: &mut Cx, f: impl FnOnce(&mut Workbench, &mut Cx) + 'static) {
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

/// Bring the vault to a usable state, then run `job` (with a job, a cancelled prompt says
/// so; without one, as from the Unlock command, a cancel is silent).
fn need(wb: &mut Workbench, cx: &mut Cx, job: Option<Job>) {
    let Some((state, kind)) = vault(wb) else { return abort(&job, wb) };
    match state {
        VaultState::Locked if kind == Some(KeyKind::Passphrase) => ask_unlock(wb, job, UNLOCK_PROMPT),
        // a key-store vault replaced in another window: opened explicitly (the service takes
        // the new vault's key from the keyring; the passphrase is not read)
        VaultState::Locked if st(wb).elsewhere => {
            send(wb, Command::Unlock { passphrase: SecretValue::from_str_copy("") }, move |wb, cx, r| match r {
                Ok(_) => {
                    if let Some(job) = job {
                        job.run(wb, cx);
                    }
                }
                Err(f) => {
                    fail(wb, &f);
                    abort(&job, wb);
                }
            });
        }
        VaultState::None { setup: Setup::Passphrase { why } } => ask_set(wb, &why, job),
        VaultState::Failed(why) => {
            wb.notify(Level::Error, &failed_text(&why));
            abort(&job, wb);
        }
        // open; or kept by the system keyring, which the service opens (or creates) itself
        VaultState::Open | VaultState::Locked | VaultState::None { setup: Setup::KeyStore } => {
            if let Some(job) = job {
                job.run(wb, cx);
            }
        }
    }
}

/// A secret step: `asking` is set while it is open; Escape (or another quick input in its
/// place) clears it, shows `on_cancel` and aborts `job`.
pub(super) fn prompt(
    wb: &mut Workbench,
    asking: Asking,
    message: &str,
    check: Option<crate::quick_input::SecretCheck>,
    on_cancel: Option<&'static str>,
    job: Option<Job>,
    on_accept: impl FnOnce(&mut Workbench, &mut Cx, SecretValue) + 'static,
) {
    super::secret_prompt(wb, message, check, move |wb, cx, v| {
        st(wb).unlock.asking = None;
        on_accept(wb, cx, v);
    });
    st(wb).unlock.asking = Some(asking);
    if let Some(q) = wb.quick.as_mut() {
        q.hooks.on_cancel = Some(Rc::new(move |wb: &mut Workbench| {
            st(wb).unlock.asking = None;
            if let Some(n) = on_cancel
                && !st(wb).closing
            {
                wb.notify(Level::Info, n);
            }
            abort(&job, wb);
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
pub(super) fn ask_new_twice(wb: &mut Workbench, on_cancel: Option<&'static str>, job: Option<Job>, done: impl FnOnce(&mut Workbench, SecretValue) + 'static) {
    let again_job = job.clone();
    prompt(wb, Asking::Set, NEW_PROMPT, Some(check_new), on_cancel, job, move |wb, _, first| {
        let retry_job = again_job.clone();
        prompt(wb, Asking::Repeat, REPEAT_PROMPT, None, on_cancel, again_job, move |wb, _, again| {
            if first.ct_eq(&again) {
                drop(again);
                done(wb, first);
            } else {
                drop((first, again));
                wb.notify(Level::Warning, MISMATCH);
                ask_new_twice(wb, on_cancel, retry_job, done);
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
fn ask_set(wb: &mut Workbench, why: &str, job: Option<Job>) {
    let detail = format!(
        "No system keyring was found ({why}). Ferrum asks for the passphrase once each time it runs. A lost passphrase cannot be recovered: the keys are gone and you start over."
    );
    let on_cancel = job.is_some().then_some(NOT_SET);
    wb.show_modal(Modal::new(SET_QUESTION, &detail, &[SET_LINK, "Cancel"], 1, move |wb, _, i| {
        if i != 0 {
            if let Some(n) = on_cancel
                && !st(wb).closing
            {
                wb.notify(Level::Info, n);
            }
            return abort(&job, wb);
        }
        let set_job = job.clone();
        ask_new_twice(wb, on_cancel, job, move |wb, new| {
            send(wb, Command::SetPassphrase { new }, move |wb, cx, r| match r {
                Ok(_) => {
                    if let Some(job) = set_job {
                        job.run(wb, cx);
                    }
                }
                Err(f) => {
                    fail(wb, &f);
                    abort(&set_job, wb);
                }
            });
        });
    }));
}

// --- unlock, lock ---------------------------------------------------------------------

/// The passphrase prompt; a wrong one asks again with [`WRONG`].
fn ask_unlock(wb: &mut Workbench, job: Option<Job>, message: &str) {
    let on_cancel = job.is_some().then_some(LOCKED);
    let mine = job.clone();
    prompt(wb, Asking::Unlock, message, None, on_cancel, job, move |wb, _, passphrase| {
        send(wb, Command::Unlock { passphrase }, move |wb, cx, r| match r {
            Ok(_) => {
                if let Some(job) = mine {
                    job.run(wb, cx);
                }
            }
            // the retry's prompt aborts the same job on Escape
            Err(f) if f.code == FailureCode::WrongPassphrase => ask_unlock(wb, mine, WRONG),
            Err(f) => {
                fail(wb, &f);
                abort(&mine, wb);
            }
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
    prompt(wb, Asking::Old, message, None, None, None, move |wb, _, old| {
        ask_new_twice(wb, None, None, move |wb, new| {
            send(wb, Command::ChangePassphrase { old, new }, |wb, _, r| match r {
                Ok(_) => {}
                Err(f) if f.code == FailureCode::WrongPassphrase => ask_change(wb, WRONG),
                Err(f) => fail(wb, &f),
            });
        });
    });
}

// --- a damaged vault ------------------------------------------------------------------

/// Start Over...: for a vault that does not open, or a locked one whose passphrase
/// is lost. An open vault is refused (lock it, or change its passphrase); with no vault
/// there is nothing to replace.
fn start_over(wb: &mut Workbench, _cx: &mut Cx) {
    match vault(wb) {
        Some((VaultState::Open, _)) => return wb.notify(Level::Info, START_OVER_OPEN),
        Some((VaultState::None { .. }, _)) => return wb.notify(Level::Info, START_OVER_NONE),
        Some(_) => {}
        None => return,
    }
    // (`VaultFile::start_new` adds "-2", "-3", ... when that name is taken)
    let detail = format!(
        "The current vault file is kept beside the new one as vault.bin.damaged-{} (a number is added if that name is taken). Every stored key must be entered again. If the vault's key is in the system keyring, saving the next key replaces it, and the kept file can then never be opened.",
        ferrum_vault::today_utc()
    );
    let m = Modal::new("Start over with an empty vault?", &detail, &["Start Over", "Cancel"], 1, |wb, _, i| {
        if i == 0 {
            send(wb, Command::StartOver, |wb, _, r| {
                if let Err(f) = r {
                    fail(wb, &f);
                }
            });
        }
    })
    .irreversible(0);
    super::show_modal(wb, m);
}

fn open_folder(wb: &mut Workbench) {
    // The directory the service uses (the legacy one while its move fails);
    // before its first snapshot, where it will be.
    let dir = st(wb).snap.as_ref().and_then(|s| s.dir.clone()).unwrap_or_else(|| ferrum_workspace::settings::config_dir().join(ferrum_vault::store::DIR_NAME));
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
    let mut out = Vec::new();
    for r in banner_whole(wb) {
        if !matches!(r.kind, CKind::Banner | CKind::Status) {
            out.push(r);
            continue;
        }
        // a banner is one sentence; rows are one line each, so it takes as many rows as its
        // words need at the side bar's default width (a narrower side bar still cuts a line)
        for (i, l) in super::form_view::wrap(&r.label, BANNER_CHARS).into_iter().enumerate() {
            out.push(CRow { key: if i == 0 { r.key.clone() } else { format!("{}:{i}", r.key) }, label: l, ..r.clone() });
        }
    }
    out
}

/// Characters of a banner line: the default side bar's text width at the small size.
const BANNER_CHARS: usize = 32;

/// How many rows the banner sentence `text` takes in the view (tests count the status row's).
pub fn banner_lines(text: &str) -> usize {
    super::form_view::wrap(text, BANNER_CHARS).len()
}

/// The banners as sentences, one row each, and the links under them.
fn banner_whole(wb: &Workbench) -> Vec<CRow> {
    if guest(wb) {
        return Vec::new();
    }
    let drift = wb.agent.custom.vault.snap.as_deref().map(|s| s.drift.as_slice()).unwrap_or_default();
    // how the vault unlocks, where a store is offered; the old key the store kept
    let (status, leftover) = (super::protect::status(wb), super::protect::leftover(wb));
    let mut rows = banner_of(vault(wb), wb.agent.custom.vault.elsewhere, status, leftover, drift);
    // the call log is best effort (calls still go): said while its last write failed
    if let Some(why) = wb.agent.custom.vault.snap.as_deref().and_then(|s| s.log_error.as_deref()) {
        rows.push(row(CKind::Banner, "logerror".into(), log_error_text(why), None));
    }
    rows
}

/// What the Vault view says while the last call-log write failed.
pub fn log_error_text(why: &str) -> String {
    format!("The call log could not be written: {why}. Requests are still sent; they are not being recorded.")
}

/// The "changed outside Ferrum" row's sentence for a non-empty drift list: a vault of before
/// the sealed copy existed is confirmed once; a changed row says agents keep the confirmed values; rows that are
/// only unconfirmed get the milder sentence. It names no setting's value.
pub const CHANGED_ROW: &str = "Some settings were changed outside Ferrum. Agents use the confirmed values until you review them.";
pub const UNCONFIRMED_ROW: &str = "Some connections are not confirmed for agents yet.";
pub const REVIEW_LINK: &str = "Review and confirm";
/// The row's second link: the list with Restore · Cancel.
pub const RESTORE_LINK: &str = "Restore Confirmed Settings...";

fn drift_sentence(drift: &[ferrum_vault::seal::Drift]) -> Option<&'static str> {
    if drift.is_empty() {
        None
    } else if drift.iter().any(|d| d.what == ferrum_vault::seal::CONFIRM_ONCE) {
        Some(ferrum_vault::seal::CONFIRM_ONCE_NOW)
    } else if drift.iter().any(|d| d.changed) {
        Some(CHANGED_ROW)
    } else {
        Some(UNCONFIRMED_ROW)
    }
}

/// [`banner_whole`] from the vault's state, whether it was replaced in another window, the
/// status row's sentence (`status`: how the vault unlocks, first, plain text), the old key's
/// sentence while the store kept it (`leftover`, with Try Again; an open vault only) and the
/// drift list. A vault replaced elsewhere is locked here: it says so and offers Unlock, never
/// Start Over (the new vault is fine; Start Over would replace it again).
fn banner_of(v: Option<(VaultState, Option<KeyKind>)>, elsewhere: bool, status: Option<String>, leftover: Option<String>, drift: &[ferrum_vault::seal::Drift]) -> Vec<CRow> {
    let open = matches!(v, Some((VaultState::Open, _)));
    let mut rows: Vec<CRow> = status.into_iter().map(|t| row(CKind::Status, "status".into(), t, None)).collect();
    if let Some(t) = leftover.filter(|_| open) {
        rows.push(row(CKind::Banner, "leftover".into(), t, None));
        rows.push(link(super::protect::TRY_AGAIN_LINK, "vault.removeLeftoverKey"));
    }
    rows.extend(state_rows(v, elsewhere, drift));
    rows
}

/// [`banner_of`]'s rows of the vault's state and of the drift list.
fn state_rows(v: Option<(VaultState, Option<KeyKind>)>, elsewhere: bool, drift: &[ferrum_vault::seal::Drift]) -> Vec<CRow> {
    match v {
        Some((VaultState::None { setup: Setup::Passphrase { .. } }, _)) => {
            vec![banner_row(NO_KEYRING_BANNER.into()), link(SET_LINK, "vault.setPassphrase")]
        }
        Some((VaultState::Locked, _)) if elsewhere => vec![banner_row(super::ELSEWHERE.into()), link(UNLOCK_LINK, "vault.unlock")],
        Some((VaultState::Locked, Some(KeyKind::Passphrase))) => vec![banner_row(LOCKED.into()), link(UNLOCK_LINK, "vault.unlock")],
        Some((VaultState::Failed(why), _)) => vec![
            banner_row(failed_text(&why)),
            link(OPEN_FOLDER_LINK, "vault.openFolder"),
            link(START_OVER_LINK, "vault.startOver"),
        ],
        Some((VaultState::Open, _)) => match drift_sentence(drift) {
            Some(t) => {
                let mut rows = vec![row(CKind::Banner, "drift".into(), t.into(), None), link(REVIEW_LINK, "vault.confirmSettings")];
                // the second answer: never for a vault of before the sealed copy existed (nothing
                // is confirmed), nor when Restore would change nothing
                if !super::actions::copyless(drift) && super::actions::restorable(drift) > 0 {
                    rows.push(link(RESTORE_LINK, "vault.restoreSettings"));
                }
                rows
            }
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// `/vault/unlock`: the secret step that is open, the banner's labels, the test
/// counter. Never a passphrase, nor its length.
pub fn dump(wb: &Workbench) -> Value {
    let secret_open = wb.quick.as_ref().is_some_and(|q| matches!(q.mode, QuickMode::Secret { .. }));
    let asking = wb.agent.custom.vault.unlock.asking.filter(|_| secret_open);
    json!({
        "asking": asking.map(Asking::name),
        "banner": banner_whole(wb).iter().map(|r| r.label.clone()).collect::<Vec<_>>(),
        "testOk": wb.agent.custom.vault.unlock.test_ok,
        "testAborted": wb.agent.custom.vault.unlock.test_aborted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_vault::seal::Drift;

    fn d(what: &str, changed: bool) -> Drift {
        Drift { what: what.into(), was: String::new(), now: String::new(), hash: String::new(), changed, grants_access: false, has_keys: false, removes_keys: false }
    }

    fn labels(rows: &[CRow]) -> Vec<&str> {
        rows.iter().map(|r| r.label.as_str()).collect()
    }

    /// The status row is first, plain (no link, not a warning), in every state; the old key's row
    /// and its Try Again follow it for an open vault only.
    #[test]
    fn the_status_row_comes_first_and_the_leftover_row_only_when_open() {
        let st = || Some("Unlocks with your passphrase.".to_string());
        let left = || Some("its old key could not be removed".to_string());
        let r = banner_of(Some((VaultState::Locked, Some(KeyKind::Passphrase))), false, st(), left(), &[]);
        assert_eq!(labels(&r), ["Unlocks with your passphrase.", LOCKED, UNLOCK_LINK], "no leftover row while locked");
        assert_eq!((r[0].kind, r[0].key.as_str(), r[0].command.is_none()), (CKind::Status, "status", true));
        let r = banner_of(Some((VaultState::Open, Some(KeyKind::Passphrase))), false, st(), left(), &[d("a: base URL", false)]);
        assert_eq!(labels(&r), ["Unlocks with your passphrase.", "its old key could not be removed", super::super::protect::TRY_AGAIN_LINK, UNCONFIRMED_ROW, REVIEW_LINK, RESTORE_LINK]);
        assert_eq!(r[2].key, "link:vault.removeLeftoverKey");
        assert!(banner_of(Some((VaultState::Open, Some(KeyKind::KeyStore))), false, None, None, &[]).is_empty(), "no store offered: nothing");
    }

    /// A vault replaced by Start Over in another window is unlocked, never started over.
    /// (`banner_of`'s new arguments, the status and the old key's rows, are
    /// None in the tests that were here before it.)
    #[test]
    fn a_vault_replaced_elsewhere_offers_unlock_not_start_over() {
        for kind in [Some(KeyKind::Passphrase), Some(KeyKind::KeyStore)] {
            let r = banner_of(Some((VaultState::Locked, kind)), true, None, None, &[]);
            assert_eq!(labels(&r), [super::super::ELSEWHERE, UNLOCK_LINK], "{kind:?}");
        }
        let r = banner_of(Some((VaultState::Locked, Some(KeyKind::Passphrase))), false, None, None, &[]);
        assert_eq!(labels(&r), [LOCKED, UNLOCK_LINK]);
        assert!(banner_of(Some((VaultState::Locked, Some(KeyKind::KeyStore))), false, None, None, &[]).is_empty());
        // a removed vault.bin is a failed vault: Start Over is what makes a new one
        let removed = "vault.bin was removed while Ferrum had it open. Start Over makes a new vault.";
        let r = banner_of(Some((VaultState::Failed(removed.into()), Some(KeyKind::Passphrase))), true, None, None, &[]);
        assert_eq!(labels(&r), [failed_text(removed).as_str(), OPEN_FOLDER_LINK, START_OVER_LINK]);
    }

    /// What Lock does not protect, said only for a vault whose key
    /// is in Windows' Credential Manager; never for a passphrase vault or another system.
    #[test]
    fn the_lock_note_is_only_for_a_windows_key_store_vault() {
        assert_eq!(
            lock_note(Some(KeyKind::KeyStore), true),
            Some("Lock stops Ferrum's agents and commands from using the keys. It does not protect them from other programs running as you: Windows Credential Manager gives them the vault's key without asking. A passphrase option is planned.")
        );
        for (kind, windows) in [(Some(KeyKind::Passphrase), true), (None, true), (Some(KeyKind::KeyStore), false), (Some(KeyKind::Passphrase), false)] {
            assert_eq!(lock_note(kind, windows), None, "{kind:?} {windows}");
        }
    }

    #[test]
    fn the_drift_row_says_which_kind_of_change_and_links_the_review() {
        let open = Some((VaultState::Open, Some(KeyKind::Passphrase)));
        assert!(banner_of(open.clone(), false, None, None, &[]).is_empty());
        let r = banner_of(open.clone(), false, None, None, &[d("a: base URL", false)]);
        assert_eq!(labels(&r), [UNCONFIRMED_ROW, REVIEW_LINK, RESTORE_LINK]); // (the row's second link)
        assert_eq!((r[0].key.as_str(), r[1].key.as_str()), ("drift", "link:vault.confirmSettings"));
        assert_eq!(r[2].key, "link:vault.restoreSettings"); // (the row's second link)
        let r = banner_of(open.clone(), false, None, None, &[d("a: base URL", false), d("b: base URL", true)]);
        assert_eq!(labels(&r), [CHANGED_ROW, REVIEW_LINK, RESTORE_LINK]); // (the row's second link)
        let r = banner_of(open, false, None, None, &[d(ferrum_vault::seal::CONFIRM_ONCE, false), d("b: base URL", true)]);
        assert_eq!(labels(&r), [ferrum_vault::seal::CONFIRM_ONCE_NOW, REVIEW_LINK]);
        // a locked vault has no list, so no row
        assert!(banner_of(Some((VaultState::Locked, Some(KeyKind::KeyStore))), false, None, None, &[d("b", true)]).is_empty());
    }
}
