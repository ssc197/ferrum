//! The Vault view: the UI on top of `ferrum-vault`, a side bar view of its
//! own (`sidebar`; in Agent Mode a page of the centre). Nothing here runs, reads or creates
//! anything until the view is first used (a `vault.*` command, or showing the view, which starts
//! it on paint in the view's `prepare`; never in a guest window): then [`ensure_started`]
//! starts the service thread and sends `Load`.
//!
//! * The service thread owns the files, the vault and the engine; this side only sends
//!   commands and keeps the last secret-free [`Snapshot`]. Events come back on a channel and
//!   the service calls the window's waker after each batch; [`on_wake`] drains them with
//!   `try_recv`, so the UI thread never waits on the service and an idle service costs no
//!   wakeup.
//! * The handle lives in [`VaultUi`] until the feature is switched off or the window (the
//!   workbench) goes away. A switch-off hands the handle to a short-lived `ferrum-vault-stop`
//!   thread (the service's own `Drop` waits for the command it is running, and that wait is never
//!   on the UI thread); [`VaultUi`] keeps that thread's `JoinHandle` and joins it when the window
//!   goes away, so quitting right after a switch-off cannot cut a multi-step operation.
//! * Every other file of this module owns its own state struct and hooks, so later work
//!   never edits this file: `tree` (the rows; dump `/vault/tree`), `view` (painting),
//!   `actions` (row actions, the folder switch), `unlock` (the vault prompts), `forms` (the
//!   template form's model; dump `/vault/form`), `form_view` (its painting),
//!   `instances` (adding and editing keys), `testing` (test runs), `import` (key files),
//!   `log` (the call log), `hub` (Claude Code's tool calls; dump `/vault/hub`), `propose` (keys
//!   proposed by agents; dump `/vault/propose`), `endpoint` (the local address,
//!   `FERRUM_VAULT_URL`; dump `/vault/endpoint`), `terminals` (the Vault terminals and their
//!   address; dump `/vault/terminals`), `protect` (the passphrase switch and the status
//!   row; dump `/vault/protect`).

pub mod actions;
pub mod card;
pub mod cards;
pub mod endpoint;
pub mod form_view;
pub mod forms;
pub mod hello;
pub mod hub;
pub mod import;
pub mod instances;
pub mod log;
pub mod propose;
pub mod protect;
pub mod quick;
pub mod sidebar;
pub mod terminals;
#[cfg(debug_assertions)]
pub mod test_store;
pub mod testing;
pub mod tree;
pub mod unlock;
pub mod view;

use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_vault::engine::SystemClock;
use ferrum_vault::keystore::{MigratingKeyStore, Setup};
use ferrum_vault::service::{Command, Event, Failure, FailureCode, Outcome, Service, ServiceConfig, Snapshot, VaultState, key_account};
use ferrum_vault::vault_file::{KdfParams, KeyKind};
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};

/// What runs when a command's `Finished` arrives (on the UI thread, from [`on_wake`]).
pub type Pending = Box<dyn FnOnce(&mut Workbench, &mut Cx, Result<Outcome, Failure>)>;

/// The section's state.
#[derive(Default)]
pub struct VaultUi {
    /// The service was started in this window (the section was used).
    pub started: bool,
    /// The last `Load` finished (a snapshot is here unless it failed).
    pub loaded: bool,
    /// The service's last snapshot: names, fields set, tests; never a value.
    pub snap: Option<Arc<Snapshot>>,
    /// The last failure shown (Load, or a command's).
    pub error: Option<String>,
    /// How many of the running service's `Snapshot::notices` were shown.
    notices_shown: usize,
    /// The vault was replaced by Start Over in another window and has not opened here since
    /// (the banner says so instead of "The vault is locked.").
    pub elsewhere: bool,
    /// Vault in Agent Mode as the last snapshot of an open vault gave it in this run
    /// (`Snapshot::agent_mode` when `Some`): None until the
    /// vault was first open, and again once the service that gave it stopped. What the app judges
    /// Agent Mode windows by ([`hub::agent_mode_allowed`]), with the file now; the service checks
    /// the copy and the file again at every call.
    pub agent_mode_seen: Option<bool>,
    /// Where the Vault in Agent Mode row and its switch were painted last, and whether the row was
    /// the view's selection (the dump's `/vault/agentMode`).
    pub agent_mode_painted: Option<(ferrum_gfx::Rect, ferrum_gfx::Rect, bool)>,
    /// The view's "New Vault Terminal" button as last painted.
    pub terminal_button: Option<ferrum_gfx::Rect>,
    /// Switches turned off while the vault was locked: (folder, template). Their copy follows
    /// at the next unlock; until then the template says so. Cleared when the vault opens.
    pub off_locked: std::collections::BTreeSet<(String, String)>,
    /// `vault.test.confirmed` runs a command now (scripted tests only): its `confirmed` (or
    /// `path`) argument may answer its question. Never set in a normal run.
    pub test_confirmed: bool,
    /// The key store the service was started with (the dump's `/vault/keyStore`: "test" in every
    /// scripted debug run, never "os" there).
    pub keystore: Option<KeyStoreChoice>,
    /// Events received from the service (tests, diagnostics: an idle service sends none).
    pub events: u64,
    /// `vault.test.secretPrompt`: the length of the accepted value (tests).
    pub test_secret_len: Option<usize>,
    pub tree: tree::Tree,
    /// `vault.open` asked the view to take the keys and select its first row (taken at paint).
    pub reveal: bool,
    /// The view's filter text (`vault.filter`, the filter box); empty when not filtering.
    pub filter: String,
    /// `vault.focusFilter` asked for the filter box (taken at paint).
    pub focus_filter: bool,
    pub form: Option<forms::TemplateForm>,
    /// The Add key form (`quick`); never open together with the template form.
    pub quick: Option<quick::QuickForm>,
    /// The CA file digest reads of the template form (off the UI thread).
    pub ca_reader: forms::CaReader,
    /// The OpenAPI documents being read, and the last attach's `cut` of each template.
    pub openapi: forms::DocUi,
    pub form_view: form_view::FormView,
    pub tests: testing::Tests,
    pub import: import::ImportUi,
    /// The hub: Claude Code's tool calls in flight, the attached connections (`hub`).
    pub hub: hub::HubUi,
    /// Keys proposed by agents: the rows in their chats, the turns' counts (`propose`).
    pub propose: propose::ProposeUi,
    /// The local address: the listener (started by the first chat that gets it), the chats'
    /// slots, the local calls in flight (`endpoint`).
    pub endpoint: endpoint::EndpointUi,
    /// The Vault terminals: their listener, tokens and requests (`terminals`).
    pub terminals: terminals::TerminalsUi,
    pub log: log::LogUi,
    pub unlock: unlock::UnlockUi,
    svc: Option<Service>,
    /// Which service runs: bumped each time one starts. A new service numbers its commands
    /// from 1 again, so a call id is only good with the generation it was sent to (the hub's
    /// cards and cancels check it).
    svc_epoch: u64,
    /// The `ferrum-vault-stop` threads still ending a service; joined when the window goes away.
    stoppers: Stoppers,
    rx: Option<Receiver<Event>>,
    pending: HashMap<u64, Pending>,
    /// [`STOPPED`] was shown for the service that ended last.
    stop_shown: bool,
    /// Save and Test requests sent and not answered: the typed keys wait in the service until the
    /// test ends, so turning Vault off then loses them.
    pub save_tests: usize,
    /// The passphrase switch is offered in this window ([`store_offered`]; the service's
    /// `protection_switch`, the dump's `/vault/storeOffered`). Set when the service starts.
    pub store_offered: bool,
    /// No key store can answer in this window's run (a scripted release run, a build without
    /// the OS store, a test run with none): the next vault after Start Over is made with Set
    /// Passphrase..., so Start Over can say what the old passphrase vault's Lock When Idle
    /// becomes. Set when the service starts.
    pub no_store: bool,
    /// Require a Passphrase... was sent and has not answered (`protect`): the status row says the
    /// change runs and the command asks nothing meanwhile. Cleared by its answer (also the one a
    /// stopped service gives every command in flight).
    pub switching: bool,
    /// The service waits for Windows Hello (an Unlock or a switch was sent; `hello`).
    pub hello_waiting: bool,
    /// Lock When Idle: the service's deadline (`Snapshot::idle_lock_at`) the one-shot
    /// `TIMER_VAULT_IDLE_LOCK` was last armed for (None: not armed). A snapshot acts only when its
    /// deadline differs from this one; nothing else arms the timer.
    pub idle_armed: Option<std::time::SystemTime>,
    /// The delay requested at that arming, in ms (`/vault/idleLock/delayMs`).
    pub idle_delay_ms: Option<u64>,
    /// How often the timer was armed in this window (`/vault/idleLock/arms`).
    pub idle_arms: u64,
    /// The token of the Lock When Idle menu open now: only its own entries choose a value
    /// (`protect::lock_when_idle`), each once.
    pub idle_menu: Option<u64>,
    /// Vault is being switched off and its open prompts are being closed: their cancel hooks say
    /// nothing (the user asked for no prompt to be cancelled).
    pub closing: bool,
}

/// The threads that end stopped services. Its `Drop` (the window going away) joins them.
#[derive(Default)]
struct Stoppers(Vec<std::thread::JoinHandle<()>>);

impl Stoppers {
    /// End `svc` on a thread of its own and keep the thread's handle. When the thread cannot be
    /// started the service is dropped here, as it was before the handle was kept (the service's
    /// `Drop` waits for the command it runs): nothing is added, and no handle is joined on the
    /// UI thread.
    fn end(&mut self, svc: Service) {
        self.0.retain(|h| !h.is_finished());
        if let Ok(h) = std::thread::Builder::new().name("ferrum-vault-stop".into()).spawn(move || drop(svc)) {
            self.0.push(h);
        }
    }
}

impl Stoppers {
    /// How many stop threads are still running (the dump's `/vault/stopping`).
    fn unfinished(&self) -> usize {
        self.0.iter().filter(|h| !h.is_finished()).count()
    }
}

impl Drop for Stoppers {
    fn drop(&mut self) {
        for h in self.0.drain(..) {
            let _ = h.join();
        }
    }
}

pub fn st(wb: &mut Workbench) -> &mut VaultUi {
    &mut wb.agent.custom.vault
}

fn ui(wb: &Workbench) -> &VaultUi {
    &wb.agent.custom.vault
}

/// Which key store a window's service gets ([`keystore_choice`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyStoreChoice {
    /// The OS store (an interactive window, and every unscripted run of a release build).
    Os,
    /// No store: a scripted run of a release build.
    Unavailable,
    /// A test store (`test_store`): a scripted or headless run of a debug build.
    Test,
}

impl KeyStoreChoice {
    /// The dump's `/vault/keyStore`.
    pub fn label(self) -> &'static str {
        match self {
            KeyStoreChoice::Os => "os",
            KeyStoreChoice::Unavailable => "none",
            KeyStoreChoice::Test => "test",
        }
    }
}

/// The store of a window: `test_mode` is `--script` (also `--windowed --script`), `headless`
/// a run with no window (`--script`, `--no-render`, `--screenshot`), `debug` is
/// `cfg!(debug_assertions)`. A debug build that a script or a harness drives never gets the OS
/// store (it gets a test store; nothing a script sets leads back). A debug window started by
/// hand, also with `FERRUM_EXIT_AFTER`, keeps the OS store. A release build is as before: no
/// store in a scripted run, the OS store otherwise.
pub fn keystore_choice(test_mode: bool, headless: bool, debug: bool) -> KeyStoreChoice {
    if test_keystore_allowed(test_mode || headless, debug) {
        KeyStoreChoice::Test
    } else if test_mode {
        KeyStoreChoice::Unavailable
    } else {
        KeyStoreChoice::Os
    }
}

/// The service's configuration for this window: the config directory, and its key store
/// ([`keystore_choice`]). The OS items are service `Ferrum Vault`: each key-store vault's own
/// item (account `vault-key-v2-<id>`, the id in its header), and the shared item of the vaults
/// of before, account `vault-key-v1`, or a per-directory account when `FERRUM_CONFIG_DIR`
/// overrides it, hashed from the variable's bytes as given so development builds never touch
/// the real vault's key. The item the builds
/// before the rename kept under `Ferrum Connections` is moved to it when it opens the vault.
/// Also: no key store can answer in this run ([`VaultUi::no_store`]).
fn config(test_mode: bool, headless: bool) -> (ServiceConfig, KeyStoreChoice, bool) {
    let overridden = std::env::var_os("FERRUM_CONFIG_DIR").map(PathBuf::from);
    let choice = keystore_choice(test_mode, headless, cfg!(debug_assertions));
    // `fake`: the store is a test file store (the switch is offered)
    // `none`: no store can answer in this run (the OS store of a build without one included)
    let (keystore, fake, none): (Arc<dyn ferrum_vault::keystore::KeyStore>, bool, bool) = match choice {
        KeyStoreChoice::Os => (Arc::new(MigratingKeyStore::os(&key_account(overridden.as_deref()))), false, !ferrum_vault::keystore::HAS_BACKEND),
        // A release build driven by a script never reads the OS key store (a
        // key-store vault stays closed; a passphrase vault needs its passphrase as always)
        KeyStoreChoice::Unavailable => (Arc::new(ferrum_vault::keystore::MemoryKeyStore::unavailable("a scripted run of a release build does not use the OS key store")), false, true),
        #[cfg(debug_assertions)]
        KeyStoreChoice::Test => match test_store::choose_dir(std::env::var_os(test_store::VAR).as_deref(), overridden.as_deref(), cfg!(windows)) {
            Ok(dir) => (Arc::new(test_store::FileKeyStore::new(&dir)), true, false),
            Err(why) => (Arc::new(ferrum_vault::keystore::MemoryKeyStore::unavailable(why)), false, true),
        },
        // (a release build never chooses it, and has no test store: fail closed)
        #[cfg(not(debug_assertions))]
        KeyStoreChoice::Test => (Arc::new(ferrum_vault::keystore::MemoryKeyStore::unavailable("no key store")), false, true),
    };
    let config = ServiceConfig {
        config_dir: ferrum_workspace::settings::config_dir(),
        keystore,
        clock: Arc::new(SystemClock::new()),
        wall: Arc::new(std::time::SystemTime::now), // Lock When Idle measures on the wall clock
        kdf: KdfParams::DEFAULT,
        protection_switch: store_offered(fake, cfg!(windows), ferrum_vault::keystore::HAS_BACKEND, choice == KeyStoreChoice::Os),
        os_roots: true,
        version: env!("CARGO_PKG_VERSION").into(),
        user_key: user_key(choice),
    };
    (config, choice, none)
}

/// Windows Hello: on Windows where the OS store is used; in a scripted debug run with
/// `FERRUM_VAULT_FAKE_HELLO=1`, the fake user key (no prompt, every system); else none.
fn user_key(choice: KeyStoreChoice) -> Option<Arc<dyn ferrum_vault::user_key::UserKey>> {
    #[cfg(debug_assertions)]
    if choice == KeyStoreChoice::Test && std::env::var_os("FERRUM_VAULT_FAKE_HELLO").is_some_and(|v| v == "1") {
        return Some(Arc::new(ferrum_vault::user_key::FakeUserKey::new()));
    }
    (cfg!(windows) && choice == KeyStoreChoice::Os).then(ferrum_vault::user_key::system)
}

/// The OS key store may be used: not in a scripted run (`--script`), in any build.
pub fn os_keystore_allowed(test_mode: bool, debug: bool) -> bool {
    keystore_choice(test_mode, false, debug) == KeyStoreChoice::Os
}

/// A test key store is used instead of the OS store (`test_store`): a scripted run of a debug
/// build (`scripted` includes a headless run).
pub fn test_keystore_allowed(scripted: bool, debug: bool) -> bool {
    debug && scripted
}

/// The passphrase switch is offered (`ServiceConfig.protection_switch`, the dump's
/// `/vault/storeOffered`): with a test file store (`fake`: a scripted debug run whose store is
/// a `test_store::FileKeyStore`, on any system), or on Windows when the build has the OS store
/// and this run uses it (`os_allowed`). Windows only in v1: macOS is not offered. The service
/// still refuses when the store does not answer.
pub fn store_offered(fake: bool, windows: bool, has_backend: bool, os_allowed: bool) -> bool {
    fake || (windows && has_backend && os_allowed)
}

/// Start the service (once per window) and send `Load`. Spawning the thread is the only
/// work done here; the files are read on the service thread.
pub fn ensure_started(wb: &mut Workbench) {
    if ui(wb).svc.is_some() {
        return;
    }
    // With Vault off nothing of it starts: a command still in flight then fails as if the
    // service had stopped. (A guest window has no Vault either.)
    if crate::features::refused(wb, crate::features::Feature::Vault, "vault_service") {
        return;
    }
    let (config, keystore, no_store) = config(wb.commands.test_mode, wb.headless);
    let offered = config.protection_switch;
    let (svc, rx) = Service::start(config, wb.waker.clone());
    let c = st(wb);
    c.keystore = Some(keystore);
    c.store_offered = offered;
    c.no_store = no_store;
    c.svc = Some(svc);
    c.rx = Some(rx);
    c.svc_epoch += 1;
    // (the next service counts its ids from the start)
    c.terminals.forget_calls();
    fresh_service(c);
    c.started = true;
    load(wb);
}

/// A new service starts: nothing the window remembers of the old one's vault stays (its
/// notices, the "replaced elsewhere" state, the switches turned off while it was locked).
fn fresh_service(c: &mut VaultUi) {
    c.notices_shown = 0;
    c.elsewhere = false;
    c.off_locked.clear();
}

/// Send `Load`; `loaded` turns true when it finishes.
fn load(wb: &mut Workbench) {
    st(wb).loaded = false;
    send(wb, Command::Load, |wb, _cx, r| {
        st(wb).loaded = true;
        match r {
            Ok(_) => st(wb).error = None,
            Err(f) => fail(wb, &f),
        }
    });
}

/// Queue a command (starting the service first if needed); `then` runs on the UI thread when
/// its `Finished` arrives. Returns the command's id.
pub fn send(wb: &mut Workbench, c: Command, then: impl FnOnce(&mut Workbench, &mut Cx, Result<Outcome, Failure>) + 'static) -> u64 {
    ensure_started(wb);
    let st = st(wb);
    let Some(svc) = st.svc.as_ref() else { return 0 };
    let id = svc.send(c);
    st.pending.insert(id, Box::new(then));
    id
}

/// Drain the service's events (never blocks). A snapshot replaces the last one; `Finished`
/// runs its [`Pending`]; test progress goes to [`testing::on_progress`]. True when anything
/// arrived that may show: not for the calls of a Vault terminal, whose program may ask without a
/// pause (what they change on the screen, [`terminals::on_wake`] says), nor for a call counted
/// that moves no budget's count by a hundredth ([`count_shows`]).
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    // Switched off: the service is gone (its channel was dropped with it), nothing to drain.
    if !wb.features.on(crate::features::Feature::Vault) {
        return false;
    }
    let mut any = false;
    while let Some(rx) = ui(wb).rx.as_ref() {
        let ev = match rx.try_recv() {
            Ok(ev) => ev,
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                service_ended(wb, cx);
                any = true;
                break;
            }
        };
        any |= match &ev {
            Event::Finished { id, .. } | Event::HubRecord { call: id, .. } => !terminals::own_call(wb, *id),
            Event::Snapshot(s) if s.only_counted => ui(wb).snap.as_deref().is_none_or(|old| count_shows(old, s)),
            _ => true,
        };
        st(wb).events += 1;
        match ev {
            Event::Snapshot(s) => {
                // what agents in Agent Mode get, before this snapshot
                let allowed = hub::agent_mode_allowed(wb);
                // Each notice once per run (the service's list only grows).
                let new: Vec<String> = s.notices.iter().skip(st(wb).notices_shown).cloned().collect();
                let c = st(wb);
                c.notices_shown = s.notices.len();
                c.elsewhere = elsewhere_of(&s);
                if matches!(s.vault, VaultState::Open) {
                    c.off_locked.clear();
                }
                let was_open = c.snap.as_deref().is_some_and(|o| matches!(o.vault, VaultState::Open));
                let closed = was_open && !matches!(s.vault, VaultState::Open);
                // the choice as an open vault gives it (a locked one says nothing about it)
                if s.agent_mode.is_some() {
                    c.agent_mode_seen = s.agent_mode;
                }
                let deadline = s.idle_lock_at;
                c.snap = Some(s);
                idle_deadline(wb, cx, deadline);
                // locked (or closed): the cards waiting for the user end, truthfully
                if closed {
                    hub::vault_closed(wb);
                }
                // Vault in Agent Mode turned on or off for agents (here, in another window, by
                // an edit of the file): the attachments follow at once, and an Agent Mode window's
                // calls end when it went off
                if hub::agent_mode_allowed(wb) != allowed {
                    hub::agent_mode_changed(wb);
                }
                forms::on_snapshot(wb);
                // a Restore's notices replace the last Restore's, as written
                let restored = new.iter().any(|n| n.starts_with(ferrum_vault::service::RESTORED));
                let (theirs, rest): (Vec<String>, Vec<String>) = new.into_iter().partition(|n| restored && actions::is_restore_notice(n));
                for n in rest {
                    wb.notify(Level::Warning, &n);
                }
                if restored {
                    actions::show_restore_notices(wb, &theirs);
                }
            }
            Event::Finished { id, result } => {
                terminals::call_done(wb, id);
                if let Some(then) = st(wb).pending.remove(&id) {
                    then(wb, cx, result);
                }
            }
            // the service's own account of a hub call, before its answer: the call's row is
            // painted from it
            Event::HubRecord { call, record } => hub::on_record(wb, call, *record),
            Event::TestProgress { run, done, total, failed } => testing::on_progress(wb, run, done, total, failed),
        }
    }
    any
}

/// Whether the count of any budget moved by a hundredth of it, or reached it: a call's own frame
/// is not worth more. Every frame painted for another reason shows the exact count.
fn count_shows(old: &Snapshot, new: &Snapshot) -> bool {
    let step = |s: &Snapshot, name: &str, per_day: u32| {
        let used = s.budget_used.get(name).copied().unwrap_or(0);
        (used >= per_day, u64::from(used) * 100 / u64::from(per_day.max(1)))
    };
    new.connections.templates.iter().any(|t| t.limits.per_day.is_some_and(|d| step(old, &t.name, d) != step(new, &t.name, d)))
}

/// Every wake: the service's events, the trash thread's answer, and the spinner's timer of the
/// running tests (the Agents wake does not run with Agents off, which Vault does not need).
pub fn on_wake_all(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut any = on_wake(wb, cx);
    // the local address's requests (its listener runs only while a chat has the address)
    any |= endpoint::on_wake(wb);
    any |= terminals::on_wake(wb);
    any |= import::on_wake(wb, cx);
    any |= forms::on_wake(wb);
    if wb.features.on(crate::features::Feature::Vault) {
        any |= crate::agent::customize::progress::tick(wb, cx);
    }
    any
}

/// `vault.open`: the Vault view (Agent Mode: its page), the keys on its tree and its first row
/// selected. Starts the service, as the view's own use does.
pub fn open(wb: &mut Workbench, cx: &mut Cx) {
    if unlock::guest(wb) {
        wb.notify(Level::Info, unlock::GUEST);
        return;
    }
    ensure_started(wb);
    st(wb).reveal = true;
    show(wb, cx);
}

/// `workbench.view.vault`: show the Vault view with the keyboard in it (in an Agent Mode window,
/// its page of the centre). Nothing starts here: the view starts the service when it is painted.
pub fn show(wb: &mut Workbench, cx: &mut Cx) {
    if unlock::guest(wb) {
        wb.notify(Level::Info, unlock::GUEST);
        return;
    }
    if wb.mode == crate::agent_mode::WindowMode::Agent {
        crate::agent_mode::pages::show(wb, cx, crate::agent_mode::pages::AgentPage::Vault);
    } else if let Some(i) = wb.sidebar.index_of(sidebar::VIEW_ID) {
        wb.sidebar.active = i;
        wb.sidebar.visible = true;
        wb.focus_sidebar(cx);
    }
    cx.request_redraw();
}

/// The view forgets what it showed (selection, scroll, filter box): Vault was switched off.
pub fn reset_view(wb: &mut Workbench) {
    crate::workbench::views::with_sidebar_of::<sidebar::VaultView, _>(wb, sidebar::VIEW_ID, |v, _| v.reset());
}

/// The page of an Agent Mode window that showed the Vault falls back to the chat (its view is gone).
pub fn leave_page(wb: &mut Workbench) {
    if wb.am.pages.page == crate::agent_mode::pages::AgentPage::Vault {
        wb.am.pages.page = crate::agent_mode::pages::AgentPage::Chat;
    }
}

/// The view is there exactly while Vault is on and the window is not a collaboration guest. A
/// guest's view waits in the feature stash (as a switched-off feature's does) and comes back
/// when the window is not a guest again. Called before each paint (it only looks), and when the
/// switch changes.
pub fn sync_view(wb: &mut Workbench) {
    let wanted = wb.features.on(crate::features::Feature::Vault) && !unlock::guest(wb);
    let present = wb.sidebar.index_of(sidebar::VIEW_ID).is_some();
    if present && !wanted {
        crate::features::stash_views(wb, crate::features::Feature::Vault);
        leave_page(wb);
    } else if !present && wanted && wb.features_installed.on(crate::features::Feature::Vault) {
        crate::features::unstash_views(wb, crate::features::Feature::Vault);
    }
}

/// The status bar's Vault item (`status.vault`): the lock state in a word and a sentence, and
/// nothing of what the vault holds. Set before each paint from the last snapshot, so it changes
/// only when the snapshot does; absent while Vault is off.
pub fn decorate_status(wb: &mut Workbench) {
    use crate::statusbar::StatusItem;
    sync_view(wb);
    // (a collaboration guest window has no Vault actions: the item would do nothing)
    if !wb.features.on(crate::features::Feature::Vault) || unlock::guest(wb) {
        wb.status.remove(STATUS_ID);
        return;
    }
    // a load that failed before any snapshot: the vault does not open (the reason stays out of the item)
    let load_failed = st(wb).loaded && st(wb).error.is_some();
    let (text, tip) = match wb.agent.custom.vault.snap.as_deref().map(|s| &s.vault) {
        None if load_failed => ("Vault needs attention", "The vault could not be opened. Click to open the Vault."),
        None => ("Vault", "Open the Vault."),
        Some(VaultState::None { .. }) => ("Vault", "There is no vault yet. Click to open the Vault."),
        Some(VaultState::Locked) => ("Vault locked", "The vault is locked. Click to open the Vault."),
        Some(VaultState::Open) => ("Vault unlocked", "The vault is unlocked. Click to open the Vault."),
        Some(VaultState::Failed(why)) if unlock::newer(why) => ("Vault needs attention", "This vault was made by a newer version of Ferrum. Update Ferrum to open it. Click to open the Vault."),
        Some(VaultState::Failed(_)) => ("Vault needs attention", "The vault could not be opened. Click to open the Vault."),
    };
    let mut tip = tip.to_string();
    // how the vault unlocks, where a store is offered: the status row's sentence
    if let Some(form) = protect::status(wb) {
        tip = format!("{tip} {form}");
    }
    // where the lock state is described: what Lock does not protect, for a vault whose key is
    // in Windows' Credential Manager only
    let snap = wb.agent.custom.vault.snap.as_deref();
    if let Some(note) = snap.filter(|s| matches!(s.vault, VaultState::Locked | VaultState::Open)).and_then(|s| unlock::lock_note(s.kind, cfg!(windows))) {
        tip = format!("{tip} {note}");
    }
    wb.status.set(StatusItem::new(STATUS_ID, text).right(40).icon(crate::icons::Icon::Lock).command("vault.open").tooltip(&tip));
}

/// The id of the status bar item.
pub const STATUS_ID: &str = "status.vault";

/// Register the section's commands (cheap: nothing starts).
pub fn install(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.register_sidebar_view(Box::new(sidebar::VaultView::new()));
    wb.commands.register(Cmd::new("vault.open", "Open Vault", |wb, cx, _| open(wb, cx)).category("Vault"));
    wb.commands.register(Cmd::new(sidebar::VIEW_ID, "Show Vault", |wb, cx, _| show(wb, cx)).category("View"));
    wb.commands.register(
        Cmd::new("vault.refresh", "Refresh", |wb, _cx, _| {
            if ui(wb).svc.is_some() {
                load(wb);
            } else {
                ensure_started(wb);
            }
        })
        .category("Vault"),
    );
    // scripted tests: the Quick Input's secret step; the accepted length lands in
    // `test_secret_len` (`/vault/testSecretLen`)
    wb.commands.register(
        Cmd::new("vault.test.secretPrompt", "Test Secret Prompt", |wb, _cx, _| {
            secret_prompt(wb, "Type a test secret", Some(ferrum_vault::secret::check_secret_value), |wb, _cx, v| {
                st(wb).test_secret_len = Some(v.len());
            });
        })
        .test_only(),
    );
    // scripted tests: the service's thread ends as if it had panicked (its handle is dropped
    // on a stopper thread, the window handles it as a disconnect)
    wb.commands.register(
        Cmd::new("vault.test.dropService", "Test Drop Vault Service", |wb, cx, _| {
            if let Some(svc) = st(wb).svc.take() {
                st(wb).stoppers.end(svc);
                service_ended(wb, cx);
            }
        })
        .test_only(),
    );
    tree::register(wb);
    view::register(wb);
    card::register(wb);
    sidebar::register(wb);
    actions::register(wb);
    unlock::register(wb);
    protect::register(wb);
    hello::register(wb);
    forms::register(wb);
    quick::register(wb);
    form_view::register(wb);
    instances::register(wb);
    testing::register(wb);
    import::register(wb);
    log::register(wb);
    cards::register(wb);
    terminals::register(wb);
}

/// Vault was turned off (alone, or because Agents was): end the service thread (its handle is
/// dropped on a thread of its own, because the drop waits for the command the service is running;
/// a request already sent finishes first, the service drains its queue) and end every command in
/// flight with [`STOPPED`], without a toast: the user turned the feature off. Called after the
/// switch changed, so no callback can start the service again ([`ensure_started`] refuses).
/// The section forgets what it showed: rows, error, the path of the last import.
pub fn stop_service(wb: &mut Workbench, cx: &mut Cx) {
    let c = st(wb);
    let svc = c.svc.take();
    let waiting = stop(c);
    wb.timers.cancel(cx, crate::workbench::TIMER_VAULT_IDLE_LOCK);
    let c = st(wb);
    c.stop_shown = true;
    c.started = false;
    c.save_tests = 0;
    c.error = None;
    c.filter.clear();
    c.focus_filter = false;
    c.reveal = false;
    c.tree.forget();
    c.import.last_path = None;
    wb.toasts.dismiss_key(import::TOAST_KEY);
    let c = st(wb);
    if let Some(svc) = svc {
        c.stoppers.end(svc);
    }
    for then in waiting {
        then(wb, cx, Err(stopped()));
    }
    hub::service_gone(wb);
    // the local address closes with Vault (its listener stops; every chat's token goes)
    endpoint::stop(wb);
    terminals::stop(wb);
}

/// Who a quick input or a modal belongs to, so that switching Vault off can close them.
pub const OWNER: &str = "vault";

/// Where a pick opened at the button `button` of the template form `form` is now (None: that
/// form is closed, another one, or not on screen in this frame; the pick closes).
pub fn form_anchor(wb: &Workbench, form: u64, button: &str) -> Option<ferrum_gfx::Rect> {
    form_view::anchor_of(wb, form, button)
}

/// Show a Vault modal (tagged, so that [`close_open`] finds it).
pub fn show_modal(wb: &mut Workbench, m: crate::modal::Modal) {
    wb.show_modal(m.with_tag(OWNER));
}

/// The quick input just opened is Vault's.
fn mark_quick(wb: &mut Workbench) {
    if let Some(q) = wb.quick.as_mut() {
        q.owner = Some(OWNER);
    }
}

/// `quick_input::open_pick`, marked as Vault's.
pub fn pick(wb: &mut Workbench, placeholder: &str, items: Vec<crate::quick_input::QuickItem>, on_pick: impl FnOnce(&mut Workbench, &mut Cx, &crate::quick_input::QuickItem) + 'static) {
    crate::quick_input::open_pick(wb, placeholder, items, on_pick);
    mark_quick(wb);
}

/// `quick_input::open_prompt`, marked as Vault's.
pub fn prompt(wb: &mut Workbench, message: &str, initial: &str, select: Option<std::ops::Range<usize>>, on_accept: impl FnOnce(&mut Workbench, &mut Cx, String) + 'static) {
    crate::quick_input::open_prompt(wb, message, initial, select, on_accept);
    mark_quick(wb);
}

/// `quick_input::open_secret_prompt`, marked as Vault's.
pub fn secret_prompt(wb: &mut Workbench, message: &str, check: Option<crate::quick_input::SecretCheck>, on_accept: impl FnOnce(&mut Workbench, &mut Cx, ferrum_vault::secret::SecretValue) + 'static) {
    crate::quick_input::open_secret_prompt(wb, message, check, on_accept);
    mark_quick(wb);
}

fn vault_quick(q: &crate::quick_input::QuickInput) -> bool {
    use crate::quick_input::QuickMode;
    q.owner == Some(OWNER) || matches!(&q.mode, QuickMode::Path(d) if vault_purpose(d.purpose))
}

/// A file dialog Vault opened (a key file, an OpenAPI document).
fn vault_purpose(p: crate::dialogs::Purpose) -> bool {
    matches!(p, crate::dialogs::Purpose::ImportKeys | crate::dialogs::Purpose::OpenApiDocument)
}

fn vault_modal(m: &crate::modal::Modal) -> bool {
    m.tag == Some(OWNER)
}

/// What is open or running in Vault: what turning it off would end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InUse {
    /// A prompt (the unlock or set-passphrase one, a pick, the import's file chooser) or a
    /// dialog (the import preview, a confirmation) of Vault is open.
    pub prompt: bool,
    /// The template form is open with changes not saved.
    pub form: bool,
    /// An import is being applied.
    pub import: bool,
    /// A test run is in flight.
    pub tests: bool,
    /// A Save and Test is in flight (its keys are not saved yet).
    pub save_test: bool,
}

impl InUse {
    pub fn any(self) -> bool {
        self.prompt || self.form || self.import || self.tests || self.save_test
    }
}

pub fn in_use(wb: &Workbench) -> InUse {
    let c = ui(wb);
    InUse {
        prompt: wb.quick.as_ref().is_some_and(vault_quick)
            || wb.modal.as_ref().is_some_and(vault_modal)
            || wb.modal_queue.iter().any(vault_modal)
            || wb.dialogs.pending_purpose().is_some_and(vault_purpose),
        form: c.form.as_ref().is_some_and(|f| f.changed()) || c.quick.as_ref().is_some_and(|q| q.changed()),
        import: c.import.stage == import::Stage::Applying,
        tests: testing::running(wb),
        save_test: c.save_tests > 0,
    }
}

/// Close what Vault has open, each through its own cancel path: the quick input's cancel hook (a
/// waiting action is aborted, an import discarded), a modal's callback with its cancel choice, the
/// import's system file dialog. Nothing is applied by this step. A callback may open the next
/// step, so it goes round until nothing of Vault is open (a bounded number of times). The
/// template form goes too (its unsaved changes with it; the user was asked first).
pub fn close_open(wb: &mut Workbench, cx: &mut Cx) {
    st(wb).closing = true;
    for _ in 0..16 {
        let mut any = false;
        if wb.quick.as_ref().is_some_and(vault_quick) {
            crate::quick_input::cancel(wb, cx);
            any = true;
        }
        if wb.dialogs.pending_purpose().is_some_and(vault_purpose) {
            crate::dialogs::cancel_open(wb);
            any = true;
        }
        let mut mine = Vec::new();
        for m in std::mem::take(&mut wb.modal_queue) {
            if vault_modal(&m) {
                mine.push(m);
            } else {
                wb.modal_queue.push_back(m);
            }
        }
        if let Some(m) = wb.modal.take_if(|m| vault_modal(m)) {
            mine.insert(0, m);
            wb.next_modal(cx);
        }
        for mut m in mine {
            any = true;
            let cancel = m.cancel;
            if let Some(cb) = m.take_callback() {
                cb(wb, cx, cancel);
            }
        }
        if !any {
            break;
        }
    }
    if st(wb).form.is_some() {
        form_view::blur(wb);
        st(wb).form = None;
    }
    // the Add key form too (its key is wiped as it drops)
    if st(wb).quick.is_some() {
        quick::close(wb);
    }
    st(wb).closing = false;
    cx.request_redraw();
}

/// Does the command's `confirmed` argument answer its question? Only under
/// `vault.test.confirmed`, a test-only command (a normal run has no such id): a keybinding,
/// the palette or any other caller that passes `"confirmed": true` still gets the question.
pub fn pre_confirmed(wb: &Workbench, a: &Value) -> bool {
    wb.agent.custom.vault.test_confirmed && a.get("confirmed").and_then(Value::as_bool) == Some(true)
}

/// The open folder as `folders.json` keys it (the agent layer's folder key).
pub fn folder_key(wb: &Workbench) -> Option<String> {
    crate::agent::customize::root_key(wb)
}

/// The failure every command in flight gets when the service thread ends.
pub const STOPPED: &str = "The vault service stopped.";

fn stopped() -> Failure {
    Failure { code: FailureCode::Io, message: STOPPED.into() }
}

/// The service's thread ended (it panicked): forget it (the next use starts a new one), show
/// it once, and end every command in flight with that failure so no run, import or prompt
/// stays in progress.
fn service_ended(wb: &mut Workbench, cx: &mut Cx) {
    let allowed = hub::agent_mode_allowed(wb);
    let waiting = stop(st(wb));
    wb.timers.cancel(cx, crate::workbench::TIMER_VAULT_IDLE_LOCK);
    fail(wb, &stopped());
    for then in waiting {
        then(wb, cx, Err(stopped()));
    }
    // what still waits for the user (cards) ends with it: nothing goes to the next service
    hub::service_gone(wb);
    // Vault in Agent Mode is not known any more (the next service's open vault says it again)
    if allowed {
        hub::agent_mode_changed(wb);
    }
}

/// Lock When Idle in the app: a snapshot's deadline, compared with the one last armed for. Only a
/// change acts: a new time arms the one-shot timer for the rest of it, None cancels it. A
/// stream of snapshots (or of agents' calls) with the same deadline arms nothing.
fn idle_deadline(wb: &mut Workbench, cx: &mut Cx, deadline: Option<std::time::SystemTime>) {
    let c = st(wb);
    if c.idle_armed == deadline {
        return;
    }
    c.idle_armed = deadline;
    match deadline {
        Some(t) => {
            // (a deadline already past: at once; the service locks before anything reaches it)
            let after = t.duration_since(std::time::SystemTime::now()).unwrap_or_default();
            c.idle_delay_ms = Some(u64::try_from(after.as_millis()).unwrap_or(u64::MAX));
            c.idle_arms += 1;
            wb.timers.request(cx, after, crate::workbench::TIMER_VAULT_IDLE_LOCK);
        }
        None => {
            c.idle_delay_ms = None;
            wb.timers.cancel(cx, crate::workbench::TIMER_VAULT_IDLE_LOCK);
        }
    }
}

/// The idle deadline's timer fired: `LockIfIdle` with the deadline it was armed for (the service
/// locks it at its next command anyway; this is what makes it happen while nobody uses the
/// window). A use the service saw meanwhile moved the deadline: it stays open, and that snapshot's
/// deadline differs from the none kept here, so it arms the timer again, once. Never arms it here.
pub fn idle_lock_fired(wb: &mut Workbench, _cx: &mut Cx) {
    let c = st(wb);
    let armed = c.idle_armed.take();
    c.idle_delay_ms = None;
    if c.svc.is_none() {
        return;
    }
    let Some(cmd) = idle_fire_command(armed) else { return };
    send(wb, cmd, |wb, _, r| {
        if let Err(f) = r {
            fail(wb, &f);
        }
    });
}

/// What the fired idle timer sends: `LockIfIdle` with the deadline it was armed for; with nothing
/// armed, nothing (never a plain Lock; the service's own idle check before
/// every command covers a real deadline).
fn idle_fire_command(armed: Option<std::time::SystemTime>) -> Option<Command> {
    armed.map(|at| Command::LockIfIdle { at })
}


/// Forget a service whose thread ended; returns the callbacks of the commands in flight, in
/// the order they were sent. From now on [`fail`] shows [`STOPPED`] once.
fn stop(c: &mut VaultUi) -> Vec<Pending> {
    c.rx = None;
    c.svc = None;
    // The next service starts from what its own `Load` says: an old `Open` must not let a
    // command skip the unlock prompt.
    c.snap = None;
    // nor an old Vault in Agent Mode let an Agent Mode window have the hub before its vault opens
    c.agent_mode_seen = None;
    c.loaded = false;
    c.stop_shown = false;
    // no deadline without a service (the timer is cancelled by the callers, which hold the timers)
    c.idle_armed = None;
    c.idle_delay_ms = None;
    c.idle_menu = None;
    let mut waiting: Vec<(u64, Pending)> = c.pending.drain().collect();
    waiting.sort_by_key(|(id, _)| *id);
    waiting.into_iter().map(|(_, p)| p).collect()
}

/// Does `f` get a toast? Everything does, except [`STOPPED`] after its first one (each
/// command in flight fails with it at once).
fn toast_once(c: &mut VaultUi, f: &Failure) -> bool {
    if f.code == FailureCode::Io && f.message == STOPPED {
        return !std::mem::replace(&mut c.stop_shown, true);
    }
    true
}

/// Record a failure and show it (an error toast with the message; messages never hold a
/// value). The service stopping is shown once, however many commands were in flight.
pub fn fail(wb: &mut Workbench, f: &Failure) {
    let c = st(wb);
    c.error = Some(f.message.clone());
    if toast_once(c, f) {
        wb.notify(Level::Error, &actions::sentence(&f.message));
    }
}

/// The service's notice of a vault replaced by Start Over in another window.
pub use ferrum_vault::service::ELSEWHERE;

/// Does the vault wait for the user's Unlock after a Start Over in another window? The
/// service's own state (`Snapshot::elsewhere`, which a second Start Over sets again), never
/// a guess from the notices; never while the vault is open here.
fn elsewhere_of(s: &Snapshot) -> bool {
    s.elsewhere && !matches!(s.vault, VaultState::Open)
}

/// `/vault/file`. Before the first snapshot (not started, or `Load` not answered yet)
/// every key is null, `state` included.
fn file_json(snap: Option<&Snapshot>) -> Value {
    let Some(s) = snap else { return json!({"state": Value::Null, "kind": Value::Null, "setup": Value::Null, "reason": Value::Null, "notices": []}) };
    let kind = |k: Option<KeyKind>| match k {
        Some(KeyKind::KeyStore) => json!("keystore"),
        Some(KeyKind::Passphrase) => json!("passphrase"),
        Some(KeyKind::UserKey) => json!("windowsHello"),
        None => Value::Null,
    };
    let (state, setup, reason) = match &s.vault {
        VaultState::None { setup: Setup::KeyStore } => ("none", json!("keystore"), Value::Null),
        VaultState::None { setup: Setup::Passphrase { why } } => ("none", json!("passphrase"), json!(why)),
        VaultState::Locked => ("locked", Value::Null, Value::Null),
        VaultState::Open => ("open", Value::Null, Value::Null),
        VaultState::Failed(why) => ("failed", Value::Null, json!(why)),
    };
    // the service's notices: sentences for the user, never a value
    json!({"state": state, "kind": kind(s.kind), "setup": setup, "reason": reason, "notices": s.notices})
}

fn counts_json(snap: Option<&Snapshot>) -> Value {
    let Some(s) = snap else { return json!({"templates": 0, "instances": 0, "noKeys": 0, "failed": 0}) };
    let c = &s.connections;
    let no_keys = c
        .instances
        .iter()
        .filter(|i| c.template(&i.template).is_some_and(|t| t.secret_fields().iter().any(|f| !i.fields_set.contains_key(*f))))
        .count();
    let failed = c.instances.iter().filter(|i| i.last_test.as_ref().is_some_and(|t| !t.ok)).count();
    json!({"templates": c.templates.len(), "instances": c.instances.len(), "noKeys": no_keys, "failed": failed})
}

/// The section's part of dump-state (`/vault`). Names, counts and states only: no
/// key of it ever holds a value, a passphrase or a part of one.
pub fn dump(wb: &Workbench) -> Value {
    let c = ui(wb);
    let snap = c.snap.as_deref();
    let mut out = json!({
        "started": c.started,
        "loaded": c.loaded,
        "rev": snap.map(|s| s.rev),
        "events": c.events,
        "file": file_json(snap),
        "drift": snap.map(|s| serde_json::to_value(&s.drift).unwrap_or_default()).unwrap_or_else(|| json!([])),
        "logError": snap.and_then(|s| s.log_error.clone()),
        "counts": counts_json(snap),
        "folder": actions::dump_folder(wb),
        "agentMode": actions::dump_agent_mode(wb),
        "error": c.error,
        "tree": tree::dump(wb),
        "form": forms::dump(wb),
        "quick": quick::dump(wb),
        "tests": testing::dump(wb),
        "import": import::dump(wb),
        "hub": hub::dump(wb),
        "propose": propose::dump(wb),
        "endpoint": endpoint::dump(wb),
        "terminals": terminals::dump(wb),
        "log": log::dump(wb),
        "unlock": unlock::dump(wb),
        "protect": protect::dump(wb),
        "hello": hello::dump(wb),
        // the deadline last armed for (ms since the Unix epoch), the delay asked then, how often,
        // and the checked entry of the Lock When Idle menu while it is open; no secret
        "idleLock": json!({
            "at": c.idle_armed.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            "delayMs": c.idle_delay_ms,
            "arms": c.idle_arms,
            "checked": protect::idle_menu_checked(wb),
        }),
        "testSecretLen": c.test_secret_len,
        "keyStore": c.keystore.map(KeyStoreChoice::label),
        "storeOffered": c.store_offered,
        "saveTests": c.save_tests,
        "stopping": c.stoppers.unfinished(),
    });
    // debug builds: how often this process called the OS key store (0 in every scripted run)
    #[cfg(debug_assertions)]
    {
        out["osKeyStoreCalls"] = json!(ferrum_vault::keystore::os_calls());
    }
    // the files without a key of their own appear only once they dump something
    for (key, v) in [("view", view::dump(wb)), ("actions", actions::dump(wb)), ("formView", form_view::dump(wb)), ("instances", instances::dump(wb))] {
        if !v.is_null() {
            out[key] = v;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every folder key the agent layer makes is one the vault accepts for a switch.
    #[test]
    fn the_vault_accepts_every_folder_key_the_app_makes() {
        use crate::host::Authority;
        let path = std::path::Path::new("/home/me/app");
        let hosts = [
            Authority::Wsl(None).label_with(""),
            Authority::Wsl(Some("Ubuntu".into())).label_with("Ubuntu"),
            Authority::Ssh("me@box".into()).label_with(""),
            Authority::Container { name: "web".into(), user: None }.label_with(""),
            Authority::Test("t".into()).label_with("t"),
            Authority::Collab("ab12".into()).label_with("host"),
        ];
        for label in hosts {
            let k = crate::agent::customize::remote_root_key(&label, path);
            assert!(ferrum_vault::model::folder_key_ok(&k), "{k}");
        }
        let local = std::env::temp_dir();
        let k = local.to_string_lossy();
        assert!(ferrum_vault::model::folder_key_ok(&k), "{k}");
        assert!(!ferrum_vault::model::folder_key_ok("catalogs: base URL"));
    }

    /// The key store by build and mode: a debug build run by a script or headless never gets
    /// the OS store; a window of either build (also a debug window started by hand with
    /// `FERRUM_EXIT_AFTER`) and every unscripted run of a release build do, as before; a
    /// scripted release run has none.
    #[test]
    fn only_a_window_a_user_runs_gets_the_os_key_store() {
        use KeyStoreChoice::*;
        for (test_mode, headless, debug, want) in [
            (false, false, false, Os),
            (false, true, false, Os),
            (true, false, false, Unavailable),
            (true, true, false, Unavailable),
            (false, false, true, Os),
            (false, true, true, Test),
            (true, false, true, Test),
            (true, true, true, Test),
        ] {
            assert_eq!(keystore_choice(test_mode, headless, debug), want, "test_mode {test_mode}, headless {headless}, debug {debug}");
        }
        assert!(test_keystore_allowed(true, true));
        assert!(!test_keystore_allowed(true, false) && !test_keystore_allowed(false, true) && !test_keystore_allowed(false, false));
        // this build: a release build compiles `config` with `debug == false` and has no
        // `test_store` module at all
        assert_eq!(keystore_choice(true, true, cfg!(debug_assertions)), if cfg!(debug_assertions) { Test } else { Unavailable });
    }

    /// The test key store (`FERRUM_TEST_KEYSTORE`) is honoured only by a debug build in a
    /// scripted (or headless) run.
    #[test]
    fn the_test_key_store_needs_a_debug_build_and_scripted_mode() {
        for (scripted, debug, want) in [(false, false, false), (true, false, false), (false, true, false), (true, true, true)] {
            assert_eq!(test_keystore_allowed(scripted, debug), want, "scripted {scripted}, debug {debug}");
        }
    }

    /// The passphrase switch is offered with a test file store on every system, and otherwise
    /// only on Windows where the build has a store and the run may use it: macOS
    /// with a backend is not offered in v1, nor is a run without a store.
    #[test]
    fn a_store_is_offered_on_windows_only_or_with_the_fake() {
        for fake in [false, true] {
            for windows in [false, true] {
                for has_backend in [false, true] {
                    for os_allowed in [false, true] {
                        let want = fake || (windows && has_backend && os_allowed);
                        assert_eq!(store_offered(fake, windows, has_backend, os_allowed), want, "fake {fake}, windows {windows}, has_backend {has_backend}, os_allowed {os_allowed}");
                    }
                }
            }
        }
        assert!(!store_offered(false, false, true, true), "macOS with its Keychain: not in v1");
        assert!(!store_offered(false, true, true, false), "a scripted release run on Windows (no store)");
        assert!(!store_offered(false, true, false, true), "a Windows build without the store");
        assert!(store_offered(false, true, true, true), "a Windows window");
        assert!(store_offered(true, false, false, false), "the test file store, on any system");
    }

    fn noop() -> Pending {
        Box::new(|_, _, _| {})
    }

    #[test]
    fn a_stopped_service_hands_back_every_callback_in_order() {
        let mut c = VaultUi { started: true, loaded: true, ..Default::default() };
        for id in [3, 1, 2] {
            c.pending.insert(id, noop());
        }
        let waiting = stop(&mut c);
        assert_eq!(waiting.len(), 3, "every command in flight gets its failure");
        assert!(c.pending.is_empty());
        assert!(!c.loaded);
        assert!(c.svc.is_none() && c.rx.is_none());
    }

    /// The service's notices (the vault replaced by Start Over in another window among
    /// them) are in dump-state, for the section's tests.
    #[test]
    fn the_dump_shows_the_services_notices() {
        let said = "The vault was replaced by Start Over in another window. Unlock to use the new vault.";
        let s = Snapshot { rev: 1, connections: Default::default(), folders: Default::default(), covered: Default::default(), terminals: Default::default(), vault: VaultState::Locked, kind: None, elsewhere: false, form_changed: false, key_leftover: None, recoverable: false, idle_lock_at: None, auto_lock: None, user_key_offered: false, user_key_hardware: None, budget_used: Default::default(), only_counted: false, previous: Default::default(), drift: Vec::new(), agent_mode: None, log_error: None, dir: None, notices: vec![said.into()] }; // the new Snapshot field (and agent_mode) // (the new Snapshot member covered) // (the new Snapshot members form_changed and key_leftover) (recoverable) (idle_lock_at and auto_lock)
        let f = file_json(Some(&s));
        assert_eq!(f["state"], "locked");
        assert_eq!(f["notices"], json!([said]));
        assert_eq!(file_json(None)["notices"], json!([]));
    }

    /// The elsewhere state is the service's: set while a vault made elsewhere
    /// waits, gone once it opens here, set again by the next Start Over elsewhere; a notice
    /// alone never sets it.
    #[test]
    fn the_elsewhere_state_lasts_until_the_vault_opens() {
        let snap = |elsewhere: bool, vault: VaultState, notices: Vec<String>| Snapshot { rev: 1, connections: Default::default(), folders: Default::default(), covered: Default::default(), terminals: Default::default(), vault, kind: None, elsewhere, form_changed: false, key_leftover: None, recoverable: false, idle_lock_at: None, auto_lock: None, user_key_offered: false, user_key_hardware: None, budget_used: Default::default(), only_counted: false, previous: Default::default(), drift: Vec::new(), agent_mode: None, log_error: None, dir: None, notices }; // the new Snapshot field (and agent_mode) // (the new Snapshot member covered) // (the new Snapshot members form_changed and key_leftover) (recoverable) (idle_lock_at and auto_lock)
        let n = vec![ELSEWHERE.to_string()];
        assert!(elsewhere_of(&snap(true, VaultState::Locked, n.clone())));
        assert!(elsewhere_of(&snap(true, VaultState::Locked, Vec::new())), "it stays while locked");
        assert!(!elsewhere_of(&snap(true, VaultState::Open, Vec::new())), "the vault opened here");
        assert!(!elsewhere_of(&snap(false, VaultState::Open, n.clone())));
        assert!(!elsewhere_of(&snap(false, VaultState::Locked, n.clone())), "the notice of an earlier one does not set it");
        assert!(elsewhere_of(&snap(true, VaultState::Locked, vec![ELSEWHERE.into(), ELSEWHERE.into()])), "a second Start Over elsewhere");
    }

    /// A new service (Vault turned off and on) starts with no window-side
    /// memory of the old one's vault.
    #[test]
    fn a_new_service_forgets_the_old_ones_vault_lines() {
        let mut c = VaultUi { elsewhere: true, notices_shown: 3, ..Default::default() };
        c.off_locked.insert(("/w".into(), "catalogs".into()));
        fresh_service(&mut c);
        assert!(!c.elsewhere && c.off_locked.is_empty() && c.notices_shown == 0);
    }

    #[test]
    fn a_stopped_service_forgets_its_snapshot() {
        let mut c = VaultUi { snap: Some(Arc::new(Snapshot { rev: 1, connections: Default::default(), folders: Default::default(), covered: Default::default(), terminals: Default::default(), vault: VaultState::Open, kind: None, elsewhere: false, form_changed: false, key_leftover: None, recoverable: false, idle_lock_at: None, auto_lock: None, user_key_offered: false, user_key_hardware: None, budget_used: Default::default(), only_counted: false, previous: Default::default(), drift: Vec::new(), agent_mode: None, log_error: None, dir: None, notices: Vec::new() })), ..Default::default() }; // the new Snapshot field (and agent_mode) // (the new Snapshot member covered) // (the new Snapshot members form_changed and key_leftover) (recoverable) (idle_lock_at and auto_lock)
        let _ = stop(&mut c);
        assert!(c.snap.is_none());
    }

    #[test]
    fn dropping_the_stoppers_joins_their_threads() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let done = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let d = done.clone();
        let h = std::thread::spawn(move || {
            let _ = rx.recv();
            d.store(true, Ordering::SeqCst);
        });
        let s = Stoppers(vec![h]);
        tx.send(()).unwrap();
        drop(s);
        assert!(done.load(Ordering::SeqCst), "the drop waited for the thread");
    }

    #[test]
    fn the_stop_is_toasted_once_and_other_failures_always() {
        let mut c = VaultUi::default();
        let _ = stop(&mut c);
        assert!(toast_once(&mut c, &stopped()));
        assert!(!toast_once(&mut c, &stopped()), "the callbacks' failures add no toast");
        assert!(!toast_once(&mut c, &stopped()));
        let other = Failure { code: FailureCode::Io, message: "connections.json: bad".into() };
        assert!(toast_once(&mut c, &other));
        assert!(toast_once(&mut c, &other));
        // the next service that ends is shown again
        let _ = stop(&mut c);
        assert!(toast_once(&mut c, &stopped()));
    }

    /// The timer with nothing armed sends nothing; armed, `LockIfIdle` with its
    /// deadline (never a plain Lock).
    #[test]
    fn a_fired_idle_timer_with_nothing_armed_sends_nothing() {
        assert!(idle_fire_command(None).is_none());
        let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        assert!(matches!(idle_fire_command(Some(at)), Some(Command::LockIfIdle { at: got }) if got == at));
    }
}
