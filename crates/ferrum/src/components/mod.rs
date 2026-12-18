//! Optional components in the editor: the list of
//! files Ferrum may download, built into the executable; where the store is; the downloads in
//! flight with their status item and cancel; removal; the `/components` state dump.
//!
//! The built-in list is what makes a downloaded file trusted. It can be replaced only by the
//! test-only `FERRUM_TEST_COMPONENTS_MANIFEST` and only in scripted test mode ([`init`]): never
//! from a setting, an environment variable in a normal run, or a workspace file.
//!
//! Nothing here runs on the UI thread except state changes and paint. A download is a
//! `ferrum_components::fetch` thread, a removal a short-lived thread; both answer on a channel
//! and call the waker. No timer and no polling: with nothing running the editor makes no wakeups
//! for this feature, and the receivers exist only while a download or a removal does.

use crate::notify::Level;
use crate::statusbar::StatusItem;
use crate::workbench::Workbench;
use crossbeam_channel::{Receiver, Sender};
use ferrum_components::fetch::{self, Event, FetchError, Job, Request};
use ferrum_components::install::{self, InstallError, Outcome};
use ferrum_components::manifest::{self, Entry};
use ferrum_components::source;
use ferrum_components::store::Store;
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};

pub mod font;
mod grammar_native;
pub mod grammar_prompt;
pub mod grammars;
pub mod language_servers;
pub mod server;

// `MANIFEST_TSV` and `BUILD_IDS`, written by `build.rs` (`embed_manifest`).
include!(concat!(env!("OUT_DIR"), "/components_manifest.rs"));

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The release page components are downloaded from (`FERRUM_RELEASE_BASE` at build time).
pub const RELEASE_BASE: &str = match option_env!("FERRUM_RELEASE_BASE") {
    Some(b) => b,
    None => "https://github.com/ssc197/ferrum/releases/download",
};

const NO_LIST: &str = "This build of Ferrum has no component list: nothing can be downloaded.";
/// The id a "remove older versions" answer carries on the removals channel.
const OLD_VERSIONS: &str = "*old";

/// What to do when a download is done: nothing more, resume a waiting connection, add the symbols
/// font, load the grammar group again, start the language server the documents wait for, or send
/// it to the host the window is connected to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    Nothing,
    ResumeRemote,
    AddSymbolsFont,
    ReloadGrammars,
    StartLanguageServer,
    /// A language server for the connected host: send it there and start it on the host.
    SendToHost,
}

// ---------------------------------------------------------------- the manifest

/// `Some(script_mode)` once [`init`] ran.
static MODE: OnceLock<bool> = OnceLock::new();
static MANIFEST: OnceLock<Vec<Entry>> = OnceLock::new();
/// What [`manifest`] gives when called before [`init`]: never the override, and never cached as
/// the answer of the run.
static EARLY: OnceLock<Vec<Entry>> = OnceLock::new();

/// Called once, from `main.rs` right after argument parsing: fixes whether the test override of
/// the component list is honoured. Only records the mode; the text is parsed on first use.
pub fn init(script_mode: bool) {
    let _ = MODE.set(script_mode);
}

/// Is this a scripted test run? (The test-only overrides of this module are honoured only then.)
fn script_mode() -> bool {
    MODE.get().copied().unwrap_or(false)
}

/// Where the component list text comes from.
#[derive(Debug, PartialEq, Eq)]
pub enum ManifestSource<'a> {
    /// The list built into the executable.
    Embedded,
    /// The test-only override: the TSV file this path names.
    TestFile(&'a str),
}

/// `initialised` is `None` before [`init`]. Only a scripted test run (`Some(true)`) with the
/// variable set uses the override.
pub fn manifest_source(initialised: Option<bool>, env: Option<&str>) -> ManifestSource<'_> {
    match (initialised, env) {
        (Some(true), Some(p)) if !p.is_empty() => ManifestSource::TestFile(p),
        _ => ManifestSource::Embedded,
    }
}

fn parse_logged(what: &str, text: &str) -> Vec<Entry> {
    manifest::parse_tsv(text).unwrap_or_else(|e| {
        log::error!("component list ({what}): {e}; every download will say there is no component list");
        Vec::new()
    })
}

fn load() -> Vec<Entry> {
    let env = std::env::var("FERRUM_TEST_COMPONENTS_MANIFEST").ok();
    match manifest_source(MODE.get().copied(), env.as_deref()) {
        ManifestSource::Embedded => parse_logged("built in", MANIFEST_TSV),
        ManifestSource::TestFile(path) => match std::fs::read_to_string(path) {
            Ok(text) => parse_logged(path, &text),
            Err(e) => {
                log::error!("component list ({path}): {e}");
                Vec::new()
            }
        },
    }
}

/// The component list of this executable. Empty in a development build.
pub fn manifest() -> &'static [Entry] {
    if MODE.get().is_none() {
        // The unit tests of this crate never run `main`, so they may ask early.
        #[cfg(not(test))]
        debug_assert!(false, "components::manifest() called before components::init()");
        return EARLY.get_or_init(|| parse_logged("built in", MANIFEST_TSV));
    }
    MANIFEST.get_or_init(load)
}

pub fn entry(id: &str) -> Option<&'static Entry> {
    manifest().iter().find(|e| e.id == id)
}

/// The name a component has in the UI.
pub fn title(id: &str) -> &'static str {
    match id {
        "server-x86_64" => "Ferrum server (x86_64)",
        "server-aarch64" => "Ferrum server (Arm64)",
        "symbols-font" => "Nerd Font symbols",
        "grammars-web" => "Syntax highlighting: Web",
        "grammars-systems" => "Syntax highlighting: Systems",
        "grammars-scripting" => "Syntax highlighting: Scripting",
        "grammars-data" => "Syntax highlighting: Data and docs",
        _ => ferrum_components::lsp::parse_id(id).map_or("Component", |(s, _)| s.long_title),
    }
}

// ---------------------------------------------------------------- where files are

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The store's root: `FERRUM_COMPONENTS_DIR`, else `<FERRUM_CONFIG_DIR>/components`, else
/// `<local data directory>/ferrum/components`, else `<home>/.local/share/ferrum/components`. Only an
/// absolute path is ever a root: a relative one would be the current directory, which may be the
/// user's project, and removal would delete from it. `None` when there is none.
fn store_root(components_dir: Option<PathBuf>, config_dir: Option<PathBuf>, data_local: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    let abs = |p: PathBuf| p.is_absolute().then_some(p);
    components_dir
        .and_then(abs)
        .or_else(|| config_dir.and_then(abs).map(|c| c.join("components")))
        .or_else(|| data_local.and_then(abs).map(|d| d.join("ferrum").join("components")))
        .or_else(|| home.and_then(abs).map(|h| h.join(".local").join("share").join("ferrum").join("components")))
}

/// The store, or `None` when this machine gives no place for one. It only builds the value: no
/// directory is made and no file read (the download worker and the install thread create the root's
/// missing parents).
pub fn store() -> Option<Store> {
    store_root(env_path("FERRUM_COMPONENTS_DIR"), env_path("FERRUM_CONFIG_DIR"), dirs::data_local_dir(), dirs::home_dir()).map(Store::new)
}

const NO_STORE: &str = "Ferrum has no folder to keep components in: no user data folder was found.";

/// `FERRUM_INSTALL_DIR`, else the executable's directory.
pub fn install_dir() -> Option<PathBuf> {
    env_path("FERRUM_INSTALL_DIR").or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)))
}

// Where a component file may be, in the order to try: the install directory, then the store
// (`located`, below). Both are listed whether or not they exist and no file is touched. A caller
// verifies each candidate in turn, takes the first that verifies and logs every refusal other
// than `Missing`, so a damaged copy in the install directory never hides a good one in the store.

/// The same candidates with where each lies (`"install directory"` or `"store"`), for log lines.
pub fn located(id: &str) -> Vec<(&'static str, PathBuf)> {
    let Some(e) = entry(id) else { return Vec::new() };
    let mut v: Vec<_> = candidates_in(install_dir().as_deref(), None, e).into_iter().map(|p| (INSTALL_DIR, p)).collect();
    v.extend(candidates_in(None, store().as_ref(), e).into_iter().map(|p| (STORE, p)));
    v
}

pub const INSTALL_DIR: &str = "install directory";
pub const STORE: &str = "store";

fn candidates_in(install: Option<&Path>, store: Option<&Store>, e: &Entry) -> Vec<PathBuf> {
    // A language server of several files for this platform is its unpacked tree in the store,
    // and nowhere else (an install directory carries no tree).
    if e.tree.is_some() && language_servers::for_this_platform(&e.id) {
        return store.map(|s| s.tree_of(e, VERSION)).into_iter().collect();
    }
    let mut v = Vec::new();
    if let Some(dir) = install {
        v.push(dir.join("components").join(&e.id).join(&e.file));
    }
    if let Some(store) = store {
        v.push(store.path_of(e, VERSION));
    }
    v
}

// ---------------------------------------------------------------- state

struct Active {
    id: String,
    job: Job,
    after: After,
    /// A channel of its own: an event of an ended job can never be taken for a later one's.
    rx: Receiver<Event>,
    progress: Option<(u64, u64)>,
}

/// What a removal thread answers.
enum Removed {
    /// This many version folders are gone.
    Done(usize),
    /// A grammar group that could not be deleted (on Windows a loaded library cannot be): the
    /// removal is recorded in `.pending-removal` and retried at the next start.
    Deferred,
    Failed(String),
}

struct Removals {
    tx: Sender<(String, Removed)>,
    rx: Receiver<(String, Removed)>,
    pending: usize,
}

/// What the scan finds for one component of the manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompState {
    Installed,
    NotInstalled,
    /// Never stored by the scan: the row shows it while a download of the component runs.
    Downloading(u8),
    /// A copy exists and none of the copies passes the size and SHA-256 check.
    Damaged,
}

/// The cached state of one component's row (the scan's answer; painting reads only this).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowState {
    pub id: String,
    pub state: CompState,
    pub bytes: u64,
    /// A file of the component is in the install directory / in the store (checked or not).
    pub in_install: bool,
    pub in_store: bool,
}

struct Scanned {
    rows: Vec<RowState>,
    old_versions_bytes: u64,
}

struct Scanning {
    rx: Receiver<Scanned>,
    /// Something changed while it ran: scan again when it ends.
    again: bool,
}

struct Installs {
    tx: Sender<Result<Outcome, String>>,
    rx: Receiver<Result<Outcome, String>>,
    pending: usize,
}

/// Downloads in flight, in the order they started (the status item shows the first), removals in
/// flight and the last failure. Receivers exist only while something runs.
#[derive(Default)]
pub struct State {
    jobs: Vec<Active>,
    removals: Option<Removals>,
    /// The Extensions view's rows, as the last scan found them (empty until the view is shown).
    pub rows: Vec<RowState>,
    pub old_versions_bytes: u64,
    /// How many scans have finished (the `/components/scans` dump).
    pub scans: u64,
    /// The view was shown: from then on a scan follows every job, install and removal.
    shown: bool,
    scan: Option<Scanning>,
    installs: Option<Installs>,
    /// A note that replaces a row's state ("Uninstalled. Takes effect after a restart.").
    notes: HashMap<String, String>,
    /// "Remove components of older versions" is running (a second click does nothing).
    old_running: bool,
    /// The font bytes being read for the live add (a short-lived thread answers once).
    font: Option<Receiver<Option<Vec<u8>>>>,
    pub last_error: Option<(String, String)>,
    /// What the last `workbench.test.grammarFromUi` found (`/components/grammarFromUi`).
    pub grammar_from_ui: Option<bool>,
    /// The grammar loader's wake count last seen (a finished load repaints the rows).
    grammar_wakes: u64,
    /// The install prompts and notices of grammar groups (`grammar_prompt`).
    pub prompts: grammar_prompt::Prompts,
    /// The install prompts of language servers (`language_servers`).
    pub server_prompts: language_servers::Prompts,
    /// The connected host's language servers: a transfer, a question, a removal under way.
    pub host: language_servers::HostState,
    /// gopls, which the user's Go builds (`crate::lsp::gopls`).
    pub gopls: crate::lsp::gopls::State,
}

fn fail(wb: &mut Workbench, id: &str, level: Level, text: &str) {
    if level == Level::Error {
        wb.components.last_error = Some((id.to_string(), text.to_string()));
    }
    wb.notify(level, text);
}

/// Is this window downloading `id` now?
pub fn is_downloading(wb: &Workbench, id: &str) -> bool {
    wb.components.jobs.iter().any(|j| j.id == id)
}

/// Start downloading `id` on its own thread. Nothing happens if it is already running (a
/// follow-up asked for now is kept). A download that cannot start is reported, and a connection
/// that waited for it is asked again, as after a failed download.
pub fn download(wb: &mut Workbench, id: &str, then: After) {
    if let Err(text) = try_download(wb, id, then) {
        if then == After::ResumeRemote && server::waiting_for(wb, id) {
            // The prompt of the connection that waits carries the reason: it is not also shown
            // as an error of its own. (The Extensions row still has it.)
            wb.components.last_error = Some((id.to_string(), text.clone()));
            server::download_ended(wb, id, false, &text);
        } else {
            fail(wb, id, Level::Error, &text);
        }
    }
}

fn try_download(wb: &mut Workbench, id: &str, then: After) -> Result<(), String> {
    // The remote server is Remote development's: nothing of it is downloaded while it is off.
    if id.starts_with("server-") && !wb.features.on(crate::features::Feature::Remote) {
        return Err("Remote development is turned off. Nothing was downloaded.".to_string());
    }
    if built_in(id) {
        return Err(format!("{} is built into this copy of Ferrum. Nothing was downloaded.", title(id)));
    }
    let Some(e) = entry(id) else {
        return Err(if manifest().is_empty() { NO_LIST.to_string() } else { format!("This build of Ferrum has no download for {}.", title(id)) });
    };
    // A grammar library or a language server built for another platform is never fetched: it
    // could not be loaded or run. The one exception is a language server for the platform of the
    // host this window is connected to: it is fetched here to be sent there.
    if !for_this_platform(e) && !language_servers::for_host(wb, id) {
        return Err(format!("{} is not available for this platform. Nothing was downloaded.", title(id)));
    }
    // Already running: nothing starts, but a follow-up asked for now is not lost.
    if let Some(a) = wb.components.jobs.iter_mut().find(|j| j.id == id) {
        a.after = merged_after(a.after, then);
        return Ok(());
    }
    let Some(store) = store() else { return Err(NO_STORE.to_string()) };
    // User layer only: a workspace must not choose where components come from.
    let setting = ferrum_workspace::settings::lookup(wb.settings.user_layer(), "ferrum.components.source")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let source = source::parse_source(&setting, RELEASE_BASE)?;
    let (tx, rx) = crossbeam_channel::unbounded();
    let req = Request { entry: e.clone(), version: VERSION.to_string(), source, store: store.root().to_path_buf(), stall: fetch::STALL, keep_archive: then == After::SendToHost || !for_this_platform(e) };
    match fetch::start_after(req, tx, wb.waker.clone(), wait_for_retry) {
        Ok(job) => {
            wb.components.last_error = wb.components.last_error.take().filter(|(i, _)| i != id);
            wb.components.notes.remove(id);
            wb.components.jobs.push(Active { id: id.to_string(), job, after: then, rx, progress: None });
            refresh_status(wb);
            // A connection that waits for it shows that it is downloading.
            wb.update_builtin_status();
            Ok(())
        }
        Err(err) => Err(format!("Ferrum could not start the download: {err}.")),
    }
}

/// The follow-up of a running download once `new` is asked of it too: the connection that waits
/// for it must resume when it ends, so a real follow-up replaces `Nothing` and is never replaced
/// by it. (One id has one kind of follow-up: the server resumes a connection, the font is added.)
fn merged_after(running: After, new: After) -> After {
    if new == After::Nothing { running } else { new }
}

/// A connection waits for `id`: if its download is running, make its follow-up resume the
/// connection and return true. False: no such download is running (the user is asked).
pub(crate) fn attach_resume(wb: &mut Workbench, id: &str) -> bool {
    match wb.components.jobs.iter_mut().find(|j| j.id == id) {
        Some(a) => {
            a.after = merged_after(a.after, After::ResumeRemote);
            true
        }
        None => false,
    }
}

/// Retry of a grammar group whose last try failed with an error that may pass.
pub fn retry(id: &str) {
    if let Some(g) = grammars::group_of(id) {
        grammars::retry(g);
    }
}

/// Cancel a download. The job reports `Failed(Cancelled)` itself at once; the UI never waits for
/// the download thread, which may live until its blocked read returns.
pub fn cancel(wb: &mut Workbench, id: &str) {
    if let Some(a) = wb.components.jobs.iter().find(|j| j.id == id) {
        a.job.cancel();
    } else {
        // No download of it runs: the status item was a transfer to the host.
        language_servers::cancel_send(wb, id);
    }
}

/// How long a removal waits for the language servers it stopped to end. A server that does not
/// answer is killed after two steps of the manager's shutdown time (1.5 s each), so this is
/// reached only when something is badly wrong; the removal is tried then all the same.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

/// Wait, at most [`STOP_WAIT`], until every flag is set (each: the process tree of a stopped
/// language server is gone). On the removal thread, never on the UI thread.
fn wait_stopped(gone: &[std::sync::Arc<std::sync::atomic::AtomicBool>]) {
    let deadline = std::time::Instant::now() + STOP_WAIT;
    while gone.iter().any(|g| !g.load(std::sync::atomic::Ordering::SeqCst)) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Remove this version's copy of `id` (a thread: `remove_dir_all`), or with `None` the stored
/// versions other than this one's. A grammar group that is in use (Windows: a loaded library, error 32
/// or 5) is recorded for the next start; every other failure is reported with its message.
///
/// A language server: the servers running from Ferrum's copy are stopped first (a running
/// program cannot be deleted on Windows) and the thread waits for them to end before it removes
/// the file, with every other stored copy of that server.
fn remove_on_thread(wb: &mut Workbench, id: Option<&str>) {
    let Some(store) = store() else { return fail(wb, id.unwrap_or(OLD_VERSIONS), Level::Error, NO_STORE) };
    let stopped = id.map(|id| language_servers::stop_for_removal(wb, id)).unwrap_or_default();
    let removals = wb.components.removals.get_or_insert_with(|| {
        let (tx, rx) = crossbeam_channel::unbounded();
        Removals { tx, rx, pending: 0 }
    });
    let tx = removals.tx.clone();
    let waker = wb.waker.clone();
    let id = id.map(str::to_string);
    let asked = id.clone();
    let root = store.root().to_path_buf();
    let injected = script_mode();
    let spawned = std::thread::Builder::new().name("ferrum-components-remove".into()).spawn(move || {
        wait_for_retry();
        wait_stopped(&stopped);
        let store = Store::new(root);
        let (key, result) = match &id {
            Some(id) if id.starts_with("lsp-") => {
                let r = store.versions_of(id).iter().try_for_each(|v| remove_one(&store, id, v, injected));
                (id.clone(), r.map_or_else(|e| Removed::Failed(e.to_string()), |()| Removed::Done(1)))
            }
            Some(id) => match remove_one(&store, id, VERSION, injected) {
                Ok(()) => (id.clone(), Removed::Done(1)),
                Err(e) if id.starts_with("grammars-") && in_use(&e) => match append_pending(store.root(), id, VERSION) {
                    Ok(()) => (id.clone(), Removed::Deferred),
                    Err(e) => (id.clone(), Removed::Failed(e.to_string())),
                },
                Err(e) => (id.clone(), Removed::Failed(e.to_string())),
            },
            None => {
                let found = store.other_versions(VERSION, manifest());
                let r = found.iter().try_for_each(|(i, v, _)| remove_one(&store, i, v, injected)).map(|()| found.len()).map_err(|e| e.to_string());
                (OLD_VERSIONS.to_string(), r.map_or_else(Removed::Failed, Removed::Done))
            }
        };
        let _ = tx.send((key, result));
        waker();
    });
    match spawned {
        Ok(_) => removals.pending += 1,
        Err(e) => {
            if removals.pending == 0 {
                wb.components.removals = None;
            }
            wb.notify(Level::Error, &format!("Ferrum could not start the removal: {e}."));
            // Nothing was removed: the servers stopped for it start again.
            if let Some(id) = &asked {
                language_servers::removal_ended(wb, id);
            }
        }
    }
}

/// One version of one component removed from the store. `injected`: a scripted test run may name
/// components (`FERRUM_TEST_REMOVE_FAIL`, comma separated ids) whose removal fails, the way a loaded
/// library fails on Windows, so the deferred removal is testable on every platform.
/// `FERRUM_TEST_REMOVE_DENY` does the same with an error that is not an in-use one.
fn remove_one(store: &Store, id: &str, version: &str, injected: bool) -> std::io::Result<()> {
    let listed = |var: &str| std::env::var(var).is_ok_and(|l| l.split(',').any(|x| x == id));
    if injected && listed("FERRUM_TEST_REMOVE_FAIL") {
        return Err(injected_in_use());
    }
    if injected && listed("FERRUM_TEST_REMOVE_DENY") {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied (test)"));
    }
    store.remove(id, version)
}

const INJECTED_IN_USE: &str = "the file is in use (test)";

fn injected_in_use() -> std::io::Error {
    std::io::Error::other(INJECTED_IN_USE)
}

/// Is this the error of a file that is open elsewhere, which a restart cures? Only on Windows
/// (sharing violation 32, access denied 5: a loaded library); everywhere else a failed removal is a
/// failure to report. The test hook's own error counts too (it has no OS code, so a real error never
/// matches it).
fn in_use(e: &std::io::Error) -> bool {
    match e.raw_os_error() {
        Some(code) => cfg!(windows) && matches!(code, 32 | 5),
        None => e.to_string() == INJECTED_IN_USE,
    }
}

pub fn remove(wb: &mut Workbench, id: &str) {
    if !manifest::is_id(id) {
        return;
    }
    // A removal must not race the commit of a download of the same component.
    if wb.components.jobs.iter().any(|j| j.id == id) {
        return fail(wb, id, Level::Warning, &format!("{} is being downloaded. Cancel the download first.", title(id)));
    }
    // Nor the commit of an Install from File or Folder.
    if wb.components.installs.is_some() {
        return fail(wb, id, Level::Warning, "Components are being installed. Try again when that is done.");
    }
    remove_on_thread(wb, Some(id));
}

/// "Remove components of older versions": a second request while one runs does nothing.
pub fn remove_old(wb: &mut Workbench) {
    if wb.components.old_running {
        return;
    }
    wb.components.old_running = true;
    remove_on_thread(wb, None);
    if wb.components.removals.is_none() {
        wb.components.old_running = false;
    }
}

/// The Uninstall button: the store's copy goes; a file in the install directory belongs to the
/// installer, which is told so.
pub fn uninstall(wb: &mut Workbench, id: &str) {
    let row = wb.components.rows.iter().find(|r| r.id == id).cloned();
    match row {
        Some(r) if r.in_install && !r.in_store => wb.notify(Level::Info, NOTE_INSTALLER),
        Some(r) if r.in_install => {
            remove(wb, id);
            wb.notify(Level::Info, NOTE_INSTALLER);
        }
        _ => remove(wb, id),
    }
}

fn refresh_status(wb: &mut Workbench) {
    let Some(first) = wb.components.jobs.first() else {
        // No download: a language server on its way to the host is shown the same way.
        match language_servers::sending_status(wb) {
            Some((text, id)) => {
                let mut item = StatusItem::new("status.components", text).left(40).command("ferrum.components.cancel").tooltip("Click to cancel");
                item.args = json!({ "id": id });
                wb.status.set(item);
            }
            None => wb.status.remove("status.components"),
        }
        return;
    };
    let (done, total) = first.progress.unwrap_or((0, 0));
    let pct = (done.min(total) * 100).checked_div(total).unwrap_or(0);
    let mut text = format!("Downloading {} {pct}%", title(&first.id));
    if wb.components.jobs.len() > 1 {
        text.push_str(&format!(" (+{} more)", wb.components.jobs.len() - 1));
    }
    let mut item = StatusItem::new("status.components", text).left(40).command("ferrum.components.cancel").tooltip("Click to cancel");
    item.args = json!({ "id": first.id });
    wb.status.set(item);
}

/// Drain the download and removal channels. Returns whether something visible changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    // A grammar group some thread loaded (a syntax worker, or the one-shot loader thread for a
    // thread that may not load): only documents whose last parse missed their grammar parse again.
    let loaded = grammars::take_loaded();
    for g in &loaded {
        grammars_arrived(wb, *g, false);
    }
    // A loader answer that a shown document's prompt waited for.
    let prompted = grammar_prompt::decide(wb);
    // A load that ended without loading (an error that may pass) changes what a row says.
    let wakes = grammars::wakes();
    let loaded = if wakes != wb.components.grammar_wakes {
        wb.components.grammar_wakes = wakes;
        true
    } else {
        !loaded.is_empty() || prompted
    };
    // The host's answers about its language servers (only while its channel is open).
    let loaded = language_servers::drain_host(wb) | loaded;
    let c = &wb.components;
    if c.jobs.is_empty() && c.removals.is_none() && c.font.is_none() && c.scan.is_none() && c.installs.is_none() {
        return loaded;
    }
    let mut changed = drain_font(wb, cx) | loaded;
    let ids: Vec<String> = wb.components.jobs.iter().map(|j| j.id.clone()).collect();
    for id in ids {
        let Some(i) = wb.components.jobs.iter().position(|j| j.id == id) else { continue };
        let events: Vec<Event> = wb.components.jobs[i].rx.try_iter().collect();
        for ev in events {
            changed = true;
            match ev {
                Event::Progress { done, total, .. } => wb.components.jobs[i].progress = Some((done, total)),
                Event::Done { path, .. } => {
                    // The job has ended: its receiver goes with it, so a late event is ignored.
                    let a = wb.components.jobs.remove(i);
                    log::info!("component {} installed at {}", a.id, path.display());
                    // The download verified it: the row says so now, the scan confirms.
                    if let Some(r) = wb.components.rows.iter_mut().find(|r| r.id == a.id) {
                        r.state = CompState::Installed;
                        r.in_store = true;
                    }
                    forget_pending(std::slice::from_ref(&a.id));
                    if let Some(g) = grammars::group_of(&a.id) {
                        grammars::installed(g);
                    }
                    then(wb, cx, a.after, &a.id);
                    rescan(wb);
                    break;
                }
                Event::Failed { error, .. } => {
                    let a = wb.components.jobs.remove(i);
                    failed(wb, &a.id, &error, a.after);
                    rescan(wb);
                    break;
                }
            }
        }
    }
    if changed {
        refresh_status(wb);
    }
    changed |= drain_removals(wb);
    changed |= drain_scan(wb);
    changed |= drain_installs(wb, cx);
    changed
}

fn failed(wb: &mut Workbench, id: &str, error: &FetchError, after: After) {
    let cancelled = *error == FetchError::Cancelled;
    fail(wb, id, if cancelled { Level::Info } else { Level::Error }, &error.message());
    // A connection that waited for this file says so: it is still waiting, and asks again.
    if after == After::ResumeRemote {
        server::download_ended(wb, id, cancelled, &server::reason(error));
    }
    wb.update_builtin_status();
}

/// What the finished download was for: resume a connection, add the font, load the grammars.
fn then(wb: &mut Workbench, cx: &mut Cx, after: After, id: &str) {
    match after {
        // A download started from Extensions, or by the connection that has since asked for the
        // same file, may end with a connection waiting for it: `resume` does nothing otherwise.
        After::Nothing | After::ResumeRemote => server::resume(wb, id),
        After::AddSymbolsFont => {
            if wb.components.font.is_none() && cx.text().symbols_source() == "none" {
                wb.components.font = font::spawn_live_read(wb.waker.clone());
            }
        }
        After::ReloadGrammars => {
            if let Some(g) = grammars::group_of(id) {
                grammars_arrived(wb, g, true);
            }
        }
        After::StartLanguageServer => language_servers::arrived(wb, id),
        After::SendToHost => language_servers::downloaded_for_host(wb, id),
    }
}

/// Grammars of `group` are there now: `installed` (a download, Install from File or Folder; the
/// library is loaded by the next request) or loaded by some thread (a syntax worker, or the one-shot
/// loader thread for the UI thread). One path for both:
/// - the group's prompt or notice, if one is shown, goes;
/// - the open documents are parsed again on their syntax workers (installed: every document of
///   the group and every injection host, from scratch, since an edit-less parse keeps the old
///   injection layers; loaded: those whose last parse missed the group, as a document or as a
///   fenced block);
/// - the agents' review, if it holds a file of the group, is computed again with the function
///   that built it (a review computed without the grammar classified it as plain text). With
///   Agents off there is no review: nothing of it runs.
fn grammars_arrived(wb: &mut Workbench, group: ferrum_syntax::GrammarGroup, installed: bool) {
    // The group's prompt ("is not installed") or notice ("could not be loaded") is no longer
    // true, however it arrived (the prompt's Install, the Extensions row, Install from File).
    wb.toasts.dismiss_key(&grammar_prompt::key(group));
    let n = wb.docs.reload_grammars(group, installed);
    log::debug!("{}: {n} open documents parsed again", group.id());
    if wb.features.on(crate::features::Feature::Agents) {
        crate::agent::review::grammar_arrived(wb, group);
    }
}

/// The font bytes of the live add, read and verified off the UI thread. Only the text system is
/// touched here.
fn drain_font(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let Some(rx) = wb.components.font.as_ref() else { return false };
    let answer = match rx.try_recv() {
        Ok(a) => a,
        Err(crossbeam_channel::TryRecvError::Empty) => return false,
        Err(crossbeam_channel::TryRecvError::Disconnected) => None,
    };
    wb.components.font = None;
    match answer {
        Some(bytes) => {
            if cx.text().add_symbols_font(bytes) {
                log::info!("component symbols-font added");
            } else {
                log::warn!("symbols-font: the text system did not accept the font");
            }
        }
        None => log::warn!("symbols-font: no verified copy to add"),
    }
    cx.request_redraw();
    true
}

fn drain_removals(wb: &mut Workbench) -> bool {
    let Some(r) = wb.components.removals.as_mut() else { return false };
    let answers: Vec<(String, Removed)> = r.rx.try_iter().collect();
    r.pending = r.pending.saturating_sub(answers.len());
    if r.pending == 0 {
        wb.components.removals = None;
    }
    let changed = !answers.is_empty();
    for (id, result) in answers {
        if id == OLD_VERSIONS {
            wb.components.old_running = false;
        }
        // The servers stopped for the removal look for their program again: gone, they are
        // "not installed" (and can be installed from the status menu); still there, they run.
        language_servers::removal_ended(wb, &id);
        match result {
            Removed::Failed(e) if id == OLD_VERSIONS => wb.notify(Level::Error, &format!("Could not remove the components of older versions: {e}.")),
            Removed::Failed(e) => wb.notify(Level::Error, &format!("Could not remove {}: {e}.", title(&id))),
            Removed::Done(0) if id == OLD_VERSIONS => wb.notify(Level::Info, "There are no components of older versions to remove."),
            Removed::Done(_) if id == OLD_VERSIONS => wb.notify(Level::Info, "Removed the components of older versions."),
            // What is loaded stays loaded: the font and the grammars go at the next start.
            Removed::Done(_) => {
                if let Some(g) = grammars::group_of(&id) {
                    grammars::invalidate(g);
                }
                // A copy in the install directory keeps the component installed after a restart.
                let also_installed = wb.components.rows.iter().any(|r| r.id == id && r.in_install);
                if (id == "symbols-font" || id.starts_with("grammars-")) && !also_installed {
                    wb.components.notes.insert(id, NOTE_RESTART.to_string());
                }
            }
            Removed::Deferred => {
                wb.components.notes.insert(id, NOTE_CLOSE.to_string());
            }
        }
    }
    if changed {
        rescan(wb);
    }
    changed
}

// ---------------------------------------------------------------- the rows of the Extensions view

pub const NOTE_RESTART: &str = "Uninstalled. Takes effect after a restart.";
pub const NOTE_CLOSE: &str = "Close Ferrum to remove it.";
pub const NOTE_INSTALLER: &str = "This component was installed with Ferrum. Use the installer to remove it.";

/// The Extensions view is painted: the first time, scan (the rows are empty until it answers).
pub fn view_shown(wb: &mut Workbench) {
    if !wb.components.shown {
        wb.components.shown = true;
        rescan(wb);
    }
}

/// Look at the component files again, on a short-lived thread (`ferrum-components-scan`): hash each
/// present file, walk the store for other versions. Does nothing until the view was shown; if a scan
/// runs, another follows it.
pub fn rescan(wb: &mut Workbench) {
    if !wb.components.shown {
        return;
    }
    if let Some(s) = wb.components.scan.as_mut() {
        s.again = true;
        return;
    }
    // A language server has one entry per platform: only this platform's is a row.
    let entries: Vec<(Entry, Vec<(bool, PathBuf)>)> =
        manifest().iter().filter(|e| !built_in(&e.id) && language_servers::for_this_platform(&e.id)).map(|e| (e.clone(), located(&e.id).into_iter().map(|(w, p)| (w == INSTALL_DIR, p)).collect())).collect();
    let root = store().map(|s| s.root().to_path_buf());
    let (tx, rx) = crossbeam_channel::bounded(1);
    let waker = wb.waker.clone();
    let spawned = std::thread::Builder::new().name("ferrum-components-scan".into()).spawn(move || {
        // No row, so no Install button, exists while the start-up removals run.
        RETRY.wait();
        let _ = tx.send(scan(entries, root));
        waker();
    });
    match spawned {
        Ok(_) => wb.components.scan = Some(Scanning { rx, again: false }),
        Err(e) => log::warn!("components: could not start the scan: {e}"),
    }
}

/// The scan itself: runs on its own thread, never on the UI thread (it hashes files and walks the
/// store). A component is `Installed` when any candidate verifies, `Damaged` when some exist and
/// none verifies.
fn scan(entries: Vec<(Entry, Vec<(bool, PathBuf)>)>, root: Option<PathBuf>) -> Scanned {
    debug_assert_eq!(std::thread::current().name(), Some("ferrum-components-scan"));
    use ferrum_components::store::{VerifyError, open_verified, verify_tree};
    let rows = entries
        .into_iter()
        .map(|(e, paths)| {
            let (mut ok, mut present, mut in_install, mut in_store) = (false, false, false, false);
            for (install, p) in &paths {
                // An unpacked tree is read whole, like a file.
                let checked = if e.tree.is_some() && language_servers::for_this_platform(&e.id) { verify_tree(p, &e).map(|_| ()) } else { open_verified(p, &e).map(|_| ()) };
                match checked {
                    Ok(()) => ok = true,
                    Err(VerifyError::Missing) => continue,
                    Err(_) => {}
                }
                present = true;
                if *install {
                    in_install = true;
                } else {
                    in_store = true;
                }
            }
            let state = if ok {
                CompState::Installed
            } else if present {
                CompState::Damaged
            } else {
                CompState::NotInstalled
            };
            RowState { id: e.id, state, bytes: e.size, in_install, in_store }
        })
        .collect();
    let old_versions_bytes = root.map(|r| Store::new(r).other_versions(VERSION, manifest()).iter().map(|(_, _, b)| b).sum()).unwrap_or(0);
    Scanned { rows, old_versions_bytes }
}

fn drain_scan(wb: &mut Workbench) -> bool {
    let Some(s) = wb.components.scan.as_ref() else { return false };
    let got = match s.rx.try_recv() {
        Ok(r) => Some(r),
        Err(crossbeam_channel::TryRecvError::Empty) => return false,
        // The thread died without an answer: the rows stay as they were, no scan loop.
        Err(crossbeam_channel::TryRecvError::Disconnected) => None,
    };
    let again = s.again;
    wb.components.scan = None;
    // What the start-up retry could not remove is said once, here: the first scan answers only after
    // it ended.
    for text in take_retry_errors() {
        wb.notify(Level::Error, &text);
    }
    if let Some(r) = got {
        wb.components.rows = r.rows;
        wb.components.old_versions_bytes = r.old_versions_bytes;
        wb.components.scans += 1;
        if again {
            rescan(wb);
        }
    }
    true
}

/// The follow-up of a component that was just stored.
pub fn after_for(id: &str) -> After {
    if id == "symbols-font" {
        After::AddSymbolsFont
    } else if id.starts_with("grammars-") {
        After::ReloadGrammars
    } else if id.starts_with("lsp-") {
        After::StartLanguageServer
    } else {
        After::Nothing
    }
}

/// `2.6 MB`.
pub fn megabytes(bytes: u64) -> String {
    server::size_text(bytes)
}

/// What a row shows as its state, from the cached scan and the downloads in flight (no file is
/// touched): a download's percentage, else the note of the last removal, else the scan's answer.
pub fn state_text(wb: &Workbench, r: &RowState) -> String {
    if let Some(p) = download_percent(wb, &r.id) {
        return format!("Downloading {p}%");
    }
    if let Some(n) = wb.components.notes.get(&r.id) {
        return n.clone();
    }
    if !available_here(&r.id) {
        return grammars::NOT_FOR_THIS_PLATFORM.to_string();
    }
    if r.state == CompState::Installed
        && let Some(p) = grammars::load_problem(&r.id)
    {
        return p;
    }
    if r.state == CompState::Installed
        && let Some(why) = grammars::failed(&r.id)
    {
        return if why.is_empty() { "Could not be loaded".to_string() } else { format!("Could not be loaded: {why}") };
    }
    match r.state {
        CompState::Installed | CompState::Downloading(_) => "Installed".into(),
        CompState::Damaged => "Damaged".into(),
        CompState::NotInstalled => format!("Not installed ({} download)", megabytes(r.bytes)),
    }
}

/// False for a grammar group whose file in the component list is for another platform, and for
/// a language server of another platform.
pub fn available_here(id: &str) -> bool {
    entry(id).map_or_else(|| language_servers::for_this_platform(id), for_this_platform)
}

/// Can this platform use `e`'s file? Only grammar libraries and language servers are bound to one.
pub fn for_this_platform(e: &Entry) -> bool {
    grammars::for_this_platform(e) && language_servers::for_this_platform(&e.id)
}

/// Is `id` carried inside this executable: the grammar groups with `bundled-grammars`, the symbols
/// font with `bundled-symbols-font`? Nothing would ever read a downloaded copy of it.
pub fn built_in(id: &str) -> bool {
    (cfg!(feature = "bundled-grammars") && id.starts_with("grammars-")) || (cfg!(feature = "bundled-symbols-font") && id == "symbols-font")
}

/// Does this build offer `e` (a row, a download, an install from a file): a component it would use,
/// so not one it carries inside, and no grammar library or language server of another platform.
pub fn offered(e: &Entry) -> bool {
    !built_in(&e.id) && for_this_platform(e)
}

/// The button a row offers.
pub fn button_label(wb: &Workbench, r: &RowState) -> &'static str {
    if is_downloading(wb, &r.id) {
        "Cancel"
    } else if r.state == CompState::Installed && grammars::failed(&r.id).is_some() {
        // An error that may pass (an open or read error): tried again on this click.
        "Retry"
    } else if r.state == CompState::Installed {
        "Uninstall"
    } else {
        "Install"
    }
}

fn download_percent(wb: &Workbench, id: &str) -> Option<u8> {
    let a = wb.components.jobs.iter().find(|j| j.id == id)?;
    let (done, total) = a.progress.unwrap_or((0, 1));
    Some(((done.min(total) * 100).checked_div(total).unwrap_or(0)) as u8)
}

// ---------------------------------------------------------------- Install from File or Folder

/// Install the component file at `path`, or the component files in the folder at `path`, on a
/// short-lived thread (`ferrum-components-install`); the answer is one notification.
pub fn install_from(wb: &mut Workbench, path: PathBuf, folder: bool) {
    if manifest().is_empty() {
        return wb.notify(Level::Error, NO_LIST);
    }
    let Some(store) = store() else { return wb.notify(Level::Error, NO_STORE) };
    // What this window can use: this platform's files, and the language servers of the host it
    // is connected to (kept here to be sent there).
    let host = language_servers::host_platform(wb);
    let installs = wb.components.installs.get_or_insert_with(|| {
        let (tx, rx) = crossbeam_channel::unbounded();
        Installs { tx, rx, pending: 0 }
    });
    let tx = installs.tx.clone();
    let waker = wb.waker.clone();
    let spawned = std::thread::Builder::new().name("ferrum-components-install".into()).spawn(move || {
        wait_for_retry();
        let _ = tx.send(install_checked(&path, folder, &store, host));
        waker();
    });
    match spawned {
        Ok(_) => installs.pending += 1,
        Err(e) => {
            if installs.pending == 0 {
                wb.components.installs = None;
            }
            wb.notify(Level::Error, &format!("Ferrum could not start the installation: {e}."));
        }
    }
}

/// On the install thread: what was picked must be what the command asks for; the file system is
/// first touched here.
fn install_checked(path: &Path, folder: bool, store: &Store, host: Option<&'static str>) -> Result<Outcome, String> {
    let shown = crate::pathfmt::escape(&path.to_string_lossy());
    if let Some(why) = crate::dialogs::path_text_refusal(&path.to_string_lossy(), cfg!(windows)) {
        return Err(format!("'{shown}' cannot be used: {why}."));
    }
    match std::fs::metadata(path) {
        Err(e) => return Err(format!("'{shown}': {e}.")),
        Ok(m) if m.is_dir() && !folder => return Err(format!("'{shown}' is a folder. Use Install Components from Folder... instead.")),
        Ok(m) if !m.is_dir() && folder => return Err(format!("'{shown}' is not a folder. Use Install Components from File... instead.")),
        Ok(_) => {}
    }
    // A grammar library for another platform is not offered (it could not be loaded), nor what this
    // executable carries inside (nothing would read it).
    let for_host = |e: &Entry| host.is_some() && ferrum_components::lsp::parse_id(&e.id).map(|(_, platform)| platform) == host;
    let usable: Vec<Entry> = manifest().iter().filter(|e| offered(e) || for_host(e)).cloned().collect();
    install::install_from_path(path, &usable, VERSION, store).map_err(|e: InstallError| e.message(VERSION))
}

/// The text of the notification for an answer: `(level, text)`.
fn install_report(r: &Result<Outcome, String>) -> (Level, String) {
    match r {
        Err(e) => (Level::Error, e.clone()),
        Ok(o) => {
            let mut lines = Vec::new();
            if !o.installed.is_empty() {
                let titles: Vec<&str> = o.installed.iter().map(|i| title(i)).collect();
                lines.push(format!("Installed: {}.", titles.join(", ")));
            }
            lines.extend(o.failed.iter().map(|(file, e)| format!("{file}: {}", e.message(VERSION))));
            let level = if o.failed.is_empty() {
                Level::Info
            } else if o.installed.is_empty() {
                Level::Error
            } else {
                Level::Warning
            };
            (level, lines.join("\n"))
        }
    }
}

fn drain_installs(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let Some(i) = wb.components.installs.as_mut() else { return false };
    let answers: Vec<_> = i.rx.try_iter().collect();
    i.pending = i.pending.saturating_sub(answers.len());
    if i.pending == 0 {
        wb.components.installs = None;
    }
    if answers.is_empty() {
        return false;
    }
    for a in answers {
        let (level, text) = install_report(&a);
        wb.notify(level, &text);
        if let Ok(o) = a {
            forget_pending(&o.installed);
            for id in &o.installed {
                if let Some(g) = grammars::group_of(id) {
                    grammars::installed(g);
                }
                wb.components.notes.remove(id);
                then(wb, cx, after_for(id), id);
            }
        }
    }
    rescan(wb);
    true
}

// ---------------------------------------------------------------- removals that wait for a restart

/// The record of removals that could not be done (a loaded library cannot be deleted on Windows):
/// `<id>\t<version>` lines in `<store root>/.pending-removal`. A dot file, so the store's listing of
/// other versions skips it. Only ever read or written off the UI thread.
const PENDING: &str = ".pending-removal";

/// The start-up retry's progress: the first scan waits for it, so no Install button exists while it
/// removes files.
struct Gate {
    /// 0 not started, 1 running, 2 done.
    state: Mutex<u8>,
    cv: Condvar,
}

impl Gate {
    const fn new() -> Gate {
        Gate { state: Mutex::new(0), cv: Condvar::new() }
    }
    fn set(&self, v: u8) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = v;
        self.cv.notify_all();
    }
    fn wait(&self) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while *g == 1 {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
    fn done(&self) -> bool {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) == 2
    }
}

static RETRY: Gate = Gate::new();

/// Ends the gate when dropped, so a retry that unwinds never leaves a worker waiting for good.
struct Release<'a>(&'a Gate);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.set(2);
    }
}

/// Runs the start-up retry's `body` and ends the gate, however `body` ends.
fn run_retry(gate: &Gate, body: impl FnOnce()) {
    let _release = Release(gate);
    body();
}

/// Wait for the retry, then run `job`: what every install, download and removal worker does first,
/// on its own thread (a condition variable, no polling).
fn after_retry(gate: &Gate, job: impl FnOnce()) {
    gate.wait();
    job();
}

/// The same, for the start-up retry of this process.
fn wait_for_retry() {
    after_retry(&RETRY, || {});
}

/// What the retry could not do and gave up on, for a notification the first time the view is shown.
static RETRY_ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn take_retry_errors() -> Vec<String> {
    std::mem::take(&mut *RETRY_ERRORS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// One lock for every read-modify-write of the record in this process; the start-up retry holds it
/// across its removals.
static PENDING_LOCK: Mutex<()> = Mutex::new(());

fn lock_pending() -> std::sync::MutexGuard<'static, ()> {
    PENDING_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Only grammar groups are ever deferred, so only they are kept: a planted line can never make the
/// start delete the font or the server. Lines are `id`, a tab, and a version of the shape of one.
fn parse_pending(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let Some((id, v)) = line.split_once('\t') else { continue };
        let ours = manifest::IDS.contains(&id) && id.starts_with("grammars-");
        if ours && ferrum_components::store::is_version(v) && !out.iter().any(|(i, x)| i == id && x == v) {
            out.push((id.to_string(), v.to_string()));
        }
    }
    out
}

/// The store root must be a plain directory: a link could lead anywhere.
fn plain_root(root: &Path) -> bool {
    std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// The recorded removals: empty when there is no record. A record that cannot be read (a linked
/// root or record, which is never followed, or one this user may not read) is an error, never an
/// empty list, so it is never replaced by a new one.
fn read_pending(root: &Path) -> std::io::Result<Vec<(String, String)>> {
    if !plain_root(root) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} is not a plain directory", root.display())));
    }
    let f = match ferrum_platform::private::open_private_read(&root.join(PENDING)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        r => r?,
    };
    let mut text = String::new();
    f.take(64 * 1024).read_to_string(&mut text)?;
    Ok(parse_pending(&text))
}

/// Replace the record by `list` (an empty list deletes it). The caller holds [`lock_pending`].
fn write_pending(root: &Path, list: &[(String, String)]) -> std::io::Result<()> {
    use std::io::Write;
    if !plain_root(root) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} is not a plain directory", root.display())));
    }
    let path = root.join(PENDING);
    if list.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let tmp = root.join(".pending-removal.new");
    let _ = std::fs::remove_file(&tmp);
    let mut f = ferrum_platform::private::create_new_private(&tmp)?;
    for (id, v) in list {
        writeln!(f, "{id}\t{v}")?;
    }
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, &path)
}

fn append_pending(root: &Path, id: &str, version: &str) -> std::io::Result<()> {
    let _g = lock_pending();
    ferrum_platform::private::ensure_private_dir(root)?;
    let mut list = read_pending(root)?;
    if !list.iter().any(|(i, v)| i == id && v == version) {
        list.push((id.to_string(), version.to_string()));
    }
    write_pending(root, &list)
}

/// What the retry did with what is left over.
#[derive(Debug, Default, PartialEq, Eq)]
struct Retried {
    /// Still in use: kept in the record for the next start.
    kept: Vec<(String, String)>,
    /// Failed for another reason: dropped from the record, with the error text.
    dropped: Vec<(String, String, String)>,
}

/// Try each recorded removal with `remove`. A failure that is an in-use one stays in the record; any
/// other is dropped from it (it would fail at every start, and `pending_removal()` must not hide the
/// group for good) and reported. The record is rewritten, or deleted when nothing stays.
fn retry_pending(root: &Path, remove: &dyn Fn(&Store, &str, &str) -> std::io::Result<()>) -> Retried {
    let _g = lock_pending();
    let mut out = Retried::default();
    let Ok(list) = read_pending(root) else { return out };
    let store = Store::new(root.to_path_buf());
    for (i, v) in list {
        match remove(&store, &i, &v) {
            Ok(()) => {}
            Err(e) if in_use(&e) => out.kept.push((i, v)),
            Err(e) => out.dropped.push((i, v, e.to_string())),
        }
    }
    if let Err(e) = write_pending(root, &out.kept) {
        log::warn!("components: could not rewrite {PENDING}: {e}");
    }
    out
}

/// The removals recorded as pending: a grammar group listed here is treated as absent by whoever
/// loads one (`grammars`), because it is about to be deleted. Reads a file: call it on a worker.
pub fn pending_removal() -> Vec<(String, String)> {
    store().and_then(|s| read_pending(s.root()).ok()).unwrap_or_default()
}

/// Called by `main` right after [`init`]: retries the recorded removals on a short-lived thread.
/// The first scan waits for it.
pub fn start_pending_removal() {
    let injected = script_mode();
    RETRY.set(1);
    let spawned = std::thread::Builder::new().name("ferrum-components-remove".into()).spawn(move || {
        run_retry(&RETRY, || {
            if let Some(store) = store() {
                let r = retry_pending(store.root(), &|s, i, v| remove_one(s, i, v, injected));
                let mut errors = RETRY_ERRORS.lock().unwrap_or_else(|e| e.into_inner());
                for (i, v, e) in r.dropped {
                    errors.push(format!("Ferrum could not remove {} ({v}): {e}. It was dropped from the list of removals to retry.", title(&i)));
                }
            }
        });
    });
    if spawned.is_err() {
        RETRY.set(2);
    }
}

/// A component was installed again: its recorded removal must not delete the new copy at the next
/// start. (Only this version's records.)
fn forget_pending(ids: &[String]) {
    let (Some(store), false) = (store(), ids.is_empty()) else { return };
    let ids = ids.to_vec();
    let root = store.root().to_path_buf();
    let _ = std::thread::Builder::new().name("ferrum-components-remove".into()).spawn(move || forget_in(&root, &ids));
}

fn forget_in(root: &Path, ids: &[String]) {
    let _g = lock_pending();
    if let Ok(list) = read_pending(root) {
        let keep: Vec<_> = list.iter().filter(|(i, v)| !(ids.contains(i) && v == VERSION)).cloned().collect();
        if keep.len() != list.len() {
            let _ = write_pending(root, &keep);
        }
    }
}

// ---------------------------------------------------------------- the dump

/// `/components`. `installed` only looks at the file's size on disk (no read, no hash): the loaders
/// verify before they use a file.
pub fn dump(wb: &Workbench) -> Value {
    let store = store();
    let installed: serde_json::Map<String, Value> = manifest()
        .iter()
        .map(|e| {
            let present = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == e.size);
            // The install directory is the first candidate when there is one.
            let install = install_dir();
            let paths = candidates_in(install.as_deref(), store.as_ref(), e);
            // A server of several files is its unpacked tree in the store: there with its listing.
            let tree = e.tree.is_some() && language_servers::for_this_platform(&e.id);
            let state = match paths.iter().position(|p| if tree { p.join(ferrum_unpack::STAMP).is_file() } else { present(p) }) {
                Some(_) if tree => json!("downloaded"),
                Some(0) if install.is_some() => json!("install"),
                Some(_) => json!("downloaded"),
                None => Value::Null,
            };
            (e.id.clone(), state)
        })
        .collect();
    let jobs: serde_json::Map<String, Value> = wb
        .components
        .jobs
        .iter()
        .map(|a| {
            let (done, total) = a.progress.unwrap_or((0, entry(&a.id).map_or(0, |e| e.size)));
            (a.id.clone(), json!({ "done": done, "total": total }))
        })
        .collect();
    let g = grammars::dump();
    #[cfg(target_os = "linux")]
    let mappings = if script_mode() { grammars::mappings() } else { Value::Null };
    #[cfg(not(target_os = "linux"))]
    let mappings = Value::Null;
    json!({
        "grammars": g["grammars"],
        "grammarHashes": g["grammarHashes"],
        "grammarIoFailures": g["grammarIoFailures"],
        "grammarFailed": g["grammarFailed"],
        "grammarDiscards": g["grammarDiscards"],
        "grammarPrompts": grammar_prompt::dump(wb),
        "serverPrompts": language_servers::dump(wb),
        "host": language_servers::dump_host(wb),
        "grammarWakes": g["grammarWakes"],
        "grammarFromUi": wb.components.grammar_from_ui,
        "grammarMappings": mappings,
        "manifest": manifest().iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
        "jobs": jobs,
        "installed": installed,
        "scans": wb.components.scans,
        "pendingRetry": RETRY.done(),
        "lastError": wb.components.last_error.as_ref().map(|(i, t)| json!([i, t])),
        "storeRoot": store.as_ref().map(|s| s.root().display().to_string()),
    })
}

// ---------------------------------------------------------------- commands

fn id_arg(a: &Value) -> Option<&str> {
    a.get("id").and_then(Value::as_str)
}

pub fn register(wb: &mut Workbench) {
    use crate::commands::Command;
    grammars::set_wake(wb.waker.clone());
    // Scripted tests only: `{"language": "<id>"}` asks for that language's grammar on the UI thread
    // (as the agent's review does) and records whether it came (`/components/grammarFromUi`).
    wb.commands.register(
        Command::new("workbench.test.grammarFromUi", "Grammar from the UI Thread (test)", |wb, _cx, a| {
            let lang = a.get("language").and_then(Value::as_str).and_then(|id| wb.docs.registry.by_id(id));
            wb.components.grammar_from_ui = Some(lang.is_some_and(|l| l.grammar().is_some()));
        })
        .test_only(),
    );
    wb.commands.register(
        Command::new("ferrum.components.install", "Install Component", |wb, cx, a| {
            let then = match a.get("then").and_then(Value::as_str) {
                None => After::Nothing,
                Some("resumeRemote") => After::ResumeRemote,
                Some("addSymbolsFont") => After::AddSymbolsFont,
                Some("reloadGrammars") => After::ReloadGrammars,
                Some("startLanguageServer") => After::StartLanguageServer,
                Some(other) => {
                    log::warn!("ferrum.components.install: unknown \"then\": {other:?}");
                    After::Nothing
                }
            };
            if let Some(id) = id_arg(a) {
                download(wb, id, then);
            }
            cx.request_redraw();
        })
        .category("Ferrum")
        .hidden(),
    );
    // The buttons of the prompt for a grammar group that is not installed.
    wb.commands.register(Command::new("ferrum.components.grammarsNotNow", "Not Now", |wb, _cx, a| grammar_prompt::not_now(wb, a)).category("Ferrum").hidden());
    wb.commands.register(Command::new("ferrum.components.grammarsDontAsk", "Don't Ask Again", |wb, _cx, a| grammar_prompt::dont_ask(wb, a)).category("Ferrum").hidden());
    // The buttons of the prompt for a language server that is not installed.
    wb.commands.register(Command::new("ferrum.components.serverNotNow", "Not Now", |wb, _cx, a| language_servers::not_now(wb, a)).category("Ferrum").hidden());
    wb.commands.register(Command::new("ferrum.components.serverDontAsk", "Don't Ask Again", |wb, _cx, a| language_servers::dont_ask(wb, a)).category("Ferrum").hidden());
    wb.commands.register(
        Command::new("ferrum.components.serverInstall", "Install Language Server", |wb, cx, a| {
            language_servers::install_command(wb, a);
            cx.request_redraw();
        })
        .category("Ferrum")
        .hidden(),
    );
    wb.commands.register(
        Command::new("ferrum.components.cancel", "Cancel Component Download", |wb, cx, a| {
            if let Some(id) = id_arg(a) {
                cancel(wb, id);
            }
            cx.request_redraw();
        })
        .category("Ferrum")
        .hidden(),
    );
    wb.commands.register(
        Command::new("ferrum.components.remove", "Remove Component", |wb, cx, a| {
            if let Some(id) = id_arg(a) {
                remove(wb, id);
            }
            cx.request_redraw();
        })
        .category("Ferrum")
        .hidden(),
    );
    wb.commands.register(
        Command::new("ferrum.components.installFromFile", "Install Components from File...", |wb, cx, _| crate::dialogs::install_component(wb, cx, false)).category("Extensions"),
    );
    wb.commands.register(
        Command::new("ferrum.components.installFromFolder", "Install Components from Folder...", |wb, cx, _| crate::dialogs::install_component(wb, cx, true))
            .category("Extensions"),
    );
    wb.commands.register(
        Command::new("ferrum.components.removeOld", "Remove Components of Older Versions", |wb, cx, _| {
            remove_old(wb);
            cx.request_redraw();
        })
        .category("Ferrum"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_of(id: &str, file: &str) -> Entry {
        Entry { id: id.into(), file: file.into(), size: 1, sha256: [0; 32], tree: None }
    }

    /// What the executable carries inside is never offered; the same id is offered by a build
    /// that leaves it out.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn what_the_executable_carries_is_not_offered() {
        let font = entry_of("symbols-font", "SymbolsNerdFontMono-Regular.ttf");
        assert_eq!(offered(&font), !cfg!(feature = "bundled-symbols-font"));
        assert_eq!(built_in("symbols-font"), cfg!(feature = "bundled-symbols-font"));
        for g in ["web", "systems", "scripting", "data"] {
            let e = entry_of(&format!("grammars-{g}"), &format!("ferrum-grammars-{g}-0.1.0-linux-x86_64.so"));
            assert_eq!(offered(&e), !cfg!(feature = "bundled-grammars"), "{g}");
        }
        // the server is never inside
        assert!(offered(&entry_of("server-x86_64", "ferrum-server-0.1.0-x86_64")));
        assert!(!built_in("server-aarch64"));
    }

    #[test]
    fn embedded_manifest_parses() {
        assert!(manifest::parse_tsv(MANIFEST_TSV).is_ok());
        assert_eq!(manifest::parse_tsv("").unwrap(), Vec::new());
    }

    #[test]
    fn build_ids_match_the_crate() {
        assert_eq!(BUILD_IDS, manifest::IDS);
    }

    #[test]
    fn a_connection_that_arrives_while_the_download_runs_keeps_its_follow_up() {
        assert_eq!(merged_after(After::Nothing, After::ResumeRemote), After::ResumeRemote);
        assert_eq!(merged_after(After::ResumeRemote, After::Nothing), After::ResumeRemote, "a later plain request does not drop it");
        assert_eq!(merged_after(After::Nothing, After::Nothing), After::Nothing);
    }

    #[test]
    fn candidates_lists_the_install_directory_first() {
        let e = entry_of("symbols-font", "font.ttf");
        let store = Store::new(PathBuf::from("/data/components"));
        let got = candidates_in(Some(Path::new("/opt/ferrum")), Some(&store), &e);
        assert_eq!(got, vec![PathBuf::from("/opt/ferrum/components/symbols-font/font.ttf"), store.path_of(&e, VERSION)]);
        assert_eq!(candidates_in(None, Some(&store), &e), vec![store.path_of(&e, VERSION)]);
        assert_eq!(candidates_in(None, None, &e), Vec::<PathBuf>::new());
    }

    #[test]
    fn override_ignored_outside_script_mode() {
        let p = Some("/tmp/test.tsv");
        assert_eq!(manifest_source(None, p), ManifestSource::Embedded, "before init");
        assert_eq!(manifest_source(Some(false), p), ManifestSource::Embedded, "a normal run");
        assert_eq!(manifest_source(Some(true), None), ManifestSource::Embedded);
        assert_eq!(manifest_source(Some(true), p), ManifestSource::TestFile("/tmp/test.tsv"));
    }

    #[test]
    fn the_store_root_is_never_relative() {
        let p = |s: &str| Some(PathBuf::from(s));
        let abs = if cfg!(windows) { "C:\\x" } else { "/x" };
        assert_eq!(store_root(p(abs), p(abs), p(abs), p(abs)), p(abs));
        assert_eq!(store_root(None, p(abs), None, None), Some(PathBuf::from(abs).join("components")));
        assert_eq!(store_root(None, None, p(abs), None), Some(PathBuf::from(abs).join("ferrum").join("components")));
        // Nothing absolute anywhere: no store, never a path under the current directory.
        assert_eq!(store_root(p("rel"), p("rel"), None, None), None);
        assert_eq!(store_root(None, None, None, None), None);
    }

    #[test]
    fn pending_lines_name_only_grammar_groups_of_this_store() {
        let got = parse_pending(
            "grammars-systems\t0.1.0\nsymbols-font\t0.1.0\nserver-x86_64\t0.1.0\n../x\t0.1.0\ngrammars-web\t../..\ngrammars-web\t0.0.9\ngrammars-systems\t0.1.0\nno tab\n",
        );
        assert_eq!(got, vec![("grammars-systems".to_string(), "0.1.0".to_string()), ("grammars-web".to_string(), "0.0.9".to_string())], "a planted font or server line is ignored");
    }

    fn put_version(root: &Path, id: &str, v: &str) {
        let f = root.join(id).join(v).join("x.so");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b"x").unwrap();
    }

    #[test]
    fn an_in_use_removal_is_kept_for_the_next_start_and_a_good_one_is_dropped() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("c");
        let store = Store::new(root.clone());
        for v in ["0.0.8", "0.0.9"] {
            put_version(&root, "grammars-web", v);
        }
        append_pending(&root, "grammars-web", "0.0.8").unwrap();
        append_pending(&root, "grammars-web", "0.0.9").unwrap();
        append_pending(&root, "grammars-web", "0.0.9").unwrap();
        assert_eq!(std::fs::read_to_string(root.join(PENDING)).unwrap(), "grammars-web\t0.0.8\ngrammars-web\t0.0.9\n", "no duplicates");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(root.join(PENDING)).unwrap().permissions().mode() & 0o777, 0o600, "owner only");
        }
        let r = retry_pending(&root, &|s, i, v| if v == "0.0.8" { Err(injected_in_use()) } else { s.remove(i, v) });
        assert_eq!(r, Retried { kept: vec![("grammars-web".to_string(), "0.0.8".to_string())], dropped: vec![] });
        assert_eq!(std::fs::read_to_string(root.join(PENDING)).unwrap(), "grammars-web\t0.0.8\n");
        assert!(root.join("grammars-web/0.0.8").exists() && !root.join("grammars-web/0.0.9").exists());
        let r = retry_pending(&root, &|s, i, v| s.remove(i, v));
        assert_eq!(r, Retried::default());
        assert!(!root.join(PENDING).exists() && !root.join("grammars-web").exists());
        // The record is skipped by the listing of other versions.
        append_pending(&root, "grammars-web", "0.0.7").unwrap();
        assert!(store.other_versions(VERSION, &[]).is_empty());
    }

    #[test]
    fn a_retry_that_fails_for_another_reason_drops_the_record_and_reports() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("c");
        put_version(&root, "grammars-web", "0.0.9");
        append_pending(&root, "grammars-web", "0.0.9").unwrap();
        let denied = |_: &Store, _: &str, _: &str| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"));
        let r = retry_pending(&root, &denied);
        assert_eq!(r.dropped, vec![("grammars-web".to_string(), "0.0.9".to_string(), "denied".to_string())]);
        assert!(r.kept.is_empty());
        assert!(!root.join(PENDING).exists(), "it would fail at every start otherwise");
        assert!(pending_in(&root).is_empty());
    }

    fn pending_in(root: &Path) -> Vec<(String, String)> {
        read_pending(root).unwrap_or_default()
    }

    #[test]
    fn only_a_windows_in_use_error_is_deferred() {
        assert!(in_use(&injected_in_use()));
        assert!(!in_use(&std::io::Error::other("something else")));
        assert!(!in_use(&std::io::Error::from_raw_os_error(13)), "permission denied on Linux is a failure");
        assert!(!in_use(&std::io::Error::from_raw_os_error(2)));
        // Sharing violation and access denied: the Windows codes, which mean "in use" only there.
        assert_eq!(in_use(&std::io::Error::from_raw_os_error(32)), cfg!(windows));
        assert_eq!(in_use(&std::io::Error::from_raw_os_error(5)), cfg!(windows));
    }

    #[test]
    fn a_forget_and_the_retry_that_overlap_leave_the_fresh_copy_and_an_empty_record() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("c");
        put_version(&root, "grammars-web", VERSION);
        append_pending(&root, "grammars-web", VERSION).unwrap();
        let ids = vec!["grammars-web".to_string()];
        let forgetter = std::sync::Mutex::new(None);
        // The retry's removal is in use; while it holds the record, the download's forget starts. The
        // forget waits for the lock, so the retry cannot write the old record back over it.
        let r = retry_pending(&root, &|_, _, _| {
            let (r2, ids2) = (root.clone(), ids.clone());
            *forgetter.lock().unwrap() = Some(std::thread::spawn(move || forget_in(&r2, &ids2)));
            Err(injected_in_use())
        });
        assert_eq!(r.kept.len(), 1);
        forgetter.lock().unwrap().take().unwrap().join().unwrap();
        assert!(pending_in(&root).is_empty(), "the forget is not undone");
        assert!(!root.join(PENDING).exists());
        assert!(root.join("grammars-web").join(VERSION).join("x.so").exists(), "the fresh copy survives");
    }

    #[test]
    fn the_first_scan_waits_for_the_retry() {
        let gate = std::sync::Arc::new(Gate::new());
        gate.set(1);
        let order = std::sync::Arc::new(Mutex::new(Vec::new()));
        let (g2, o2) = (gate.clone(), order.clone());
        let scan = std::thread::spawn(move || {
            g2.wait();
            o2.lock().unwrap().push("scan answers");
        });
        order.lock().unwrap().push("retry ends");
        gate.set(2);
        scan.join().unwrap();
        assert_eq!(*order.lock().unwrap(), vec!["retry ends", "scan answers"]);
        assert!(gate.done());
        // Never started: nothing waits.
        Gate::new().wait();
    }

    #[test]
    fn the_gate_is_released_even_when_the_retry_unwinds() {
        let gate = std::sync::Arc::new(Gate::new());
        gate.set(1);
        let g2 = gate.clone();
        let t = std::thread::spawn(move || run_retry(&g2, || panic!("retry failed")));
        assert!(t.join().is_err());
        assert!(gate.done(), "the gate was released by the drop guard");
        gate.wait();
    }

    #[test]
    fn a_job_runs_only_after_the_retry_has_ended() {
        let gate = std::sync::Arc::new(Gate::new());
        gate.set(1);
        let (go_tx, go_rx) = crossbeam_channel::bounded::<()>(1);
        let g2 = gate.clone();
        let releaser = std::thread::spawn(move || {
            go_rx.recv().unwrap();
            g2.set(2);
        });
        go_tx.send(()).unwrap();
        let mut saw = None;
        after_retry(&gate, || saw = Some(gate.done()));
        releaser.join().unwrap();
        assert_eq!(saw, Some(true), "the job saw the retry already ended");
        // Never started: nothing waits.
        after_retry(&Gate::new(), || {});
    }

    /// A record this user cannot read is a refusal: it is not taken for an empty one and replaced.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_record_is_not_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("c");
        put_version(&root, "grammars-web", "0.0.9");
        append_pending(&root, "grammars-web", "0.0.9").unwrap();
        std::fs::set_permissions(root.join(PENDING), std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(root.join(PENDING)).is_ok() {
            eprintln!("skipped: this user reads a file of mode 000 (root)");
            return;
        }
        let r = append_pending(&root, "grammars-web", "0.0.8");
        std::fs::set_permissions(root.join(PENDING), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(r.is_err(), "an unreadable record was replaced");
        assert_eq!(std::fs::read_to_string(root.join(PENDING)).unwrap(), "grammars-web\t0.0.9\n");
    }

    #[test]
    fn the_record_is_neither_read_nor_written_through_a_link() {
        #[cfg(unix)]
        {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("c");
            std::fs::create_dir_all(&root).unwrap();
            let other = d.path().join("other");
            std::fs::write(&other, "grammars-web\t0.0.9\n").unwrap();
            std::os::unix::fs::symlink(&other, root.join(PENDING)).unwrap();
            assert!(read_pending(&root).is_err(), "a linked record");
            // A linked root with a record in its target.
            let target = d.path().join("target");
            std::fs::create_dir_all(&target).unwrap();
            std::fs::write(target.join(PENDING), "grammars-web\t0.0.9\n").unwrap();
            let link = d.path().join("link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(read_pending(&link).is_err());
            assert!(write_pending(&link, &[("grammars-web".into(), "0.0.8".into())]).is_err());
            assert!(write_pending(&link, &[]).is_err());
            assert_eq!(std::fs::read_to_string(target.join(PENDING)).unwrap(), "grammars-web\t0.0.9\n", "the target is untouched");
            assert!(!target.join(".pending-removal.new").exists());
            forget_in(&link, &["grammars-web".to_string()]);
            let r = retry_pending(&link, &|_, _, _| Ok(()));
            assert_eq!(r, Retried::default());
            assert_eq!(std::fs::read_to_string(target.join(PENDING)).unwrap(), "grammars-web\t0.0.9\n");
        }
    }

    #[test]
    fn the_scan_tells_installed_damaged_and_missing_apart() {
        let d = tempfile::tempdir().unwrap();
        let mut h = ferrum_components::hash::Sha256::new();
        h.update(b"abcd");
        let digest = h.finish();
        let e = |id: &str| Entry { id: id.into(), file: "f".into(), size: 4, sha256: digest, tree: None };
        let (good, bad) = (d.path().join("good"), d.path().join("bad"));
        std::fs::write(&good, b"abcd").unwrap();
        std::fs::write(&bad, b"abce").unwrap();
        let entries = vec![
            (e("a"), vec![(true, bad.clone()), (false, good.clone())]),
            (e("b"), vec![(true, bad.clone()), (false, d.path().join("none"))]),
            (e("c"), vec![(true, d.path().join("none"))]),
        ];
        // The scan insists on running on its own thread.
        let r = std::thread::Builder::new().name("ferrum-components-scan".into()).spawn(move || scan(entries, None)).unwrap().join().unwrap();
        let st: Vec<_> = r.rows.iter().map(|r| (r.state, r.in_install, r.in_store)).collect();
        assert_eq!(st, vec![(CompState::Installed, true, true), (CompState::Damaged, true, false), (CompState::NotInstalled, false, false)]);
    }

    #[test]
    fn titles_cover_every_id() {
        for id in manifest::IDS {
            assert_ne!(title(id), "Component", "{id}");
        }
    }
}
