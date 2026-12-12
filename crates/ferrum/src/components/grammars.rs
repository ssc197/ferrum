//! The tree-sitter grammars as components: the
//! `GrammarSource` of a build without `bundled-grammars`. A grammar group's library is loaded only
//! from a handle whose bytes were hashed through that same handle and matched the entry of the
//! component list built into the executable (size, then SHA-256), and only on a marked thread: a
//! `ferrum-syntax` worker or the one-shot `ferrum-grammar-load` thread. The UI thread never opens,
//! hashes or loads a library; it may take a language from a group that is already loaded.
//!
//! Per group: a `Mutex<GroupState>` and a generation. A `Missing` or `Refused` answer is kept until
//! the generation changes ([`invalidate`]): the syntax state asks for its grammar on every parse
//! (every keystroke of every open document of the group), so a refused file is opened and hashed
//! once per generation, not per keystroke. A failure that may pass (an open or read error) is kept
//! for the current attempt only: the attempt advances on a user-visible event, never on a parse
//! (a document of the group, or an injection host, is opened: [`opened`]; Retry in the Extensions
//! row: [`retry`]; an install or removal: [`invalidate`]). No count, no timer. A `Loaded` group stays loaded for the life of the
//! process: its library is never unloaded (a `tree_sitter::Language` points into it), even when
//! the group is removed or installed again. The component list pins one SHA-256 per group, so a
//! file installed again for a loaded group has the same bytes as the one loaded.
//!
//! With `bundled-grammars` (the default) [`install_source`] does nothing and nothing here is ever
//! consulted. With no entry for a group (a development build) nothing is loaded from outside the
//! binary.

use super::grammar_native::{self, Lib, Refusal};
use super::{STORE, VERSION, entry, located};
use ferrum_components::manifest::Entry;
use ferrum_components::store::{VerifyError, open_verified};
use ferrum_syntax::{GrammarGroup, GrammarSource};
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};

pub const GROUPS: [GrammarGroup; 4] = [GrammarGroup::Web, GrammarGroup::Systems, GrammarGroup::Scripting, GrammarGroup::Data];

/// The name of the one-shot loader thread.
pub const LOADER_THREAD: &str = "ferrum-grammar-load";
/// The name of the per-document syntax workers (`docs/syntax.rs`).
const SYNTAX_THREAD: &str = "ferrum-syntax";

/// What a row says when the component list holds a library for another platform.
pub const NOT_FOR_THIS_PLATFORM: &str = "Not available for this platform";

enum GroupState {
    Untried,
    /// Kept for the life of the process.
    Loaded(Lib),
    /// No file (or no usable entry); the generation at which this was found.
    Missing(u64),
    /// A file existed and none verified and loaded; the generation at which this was found.
    Refused(u64),
    /// An error that may pass (open, read, too many open files): kept for this generation and
    /// attempt only, then tried again.
    Failed { generation: u64, attempt: u64 },
}

const SHOWN_UNTRIED: u8 = 0;
const SHOWN_LOADED: u8 = 1;
const SHOWN_MISSING: u8 = 2;
const SHOWN_REFUSED: u8 = 3;
const SHOWN_FAILED: u8 = 4;

struct Slot {
    state: Mutex<GroupState>,
    generation: AtomicU64,
    /// The state as the dump and the rows read it (never locks the mutex).
    shown: AtomicU8,
    /// How many times the loader hashed a file of this group to the end (a match or a mismatch; a
    /// size mismatch, a non-file or an IO error hashes nothing and is not counted).
    hashes: AtomicU64,
    /// Libraries loaded and then given up (`Lib::discard`): each keeps a descriptor for life.
    discards: AtomicU64,
    /// `(generation, n)`: failures that may pass, in that generation (`/components/grammarIoFailures`).
    io_failures: Mutex<(u64, u32)>,
    /// The attempt: advanced by a user-visible event while the group is `Failed`.
    attempt: AtomicU64,
    /// `(generation, attempt)` of the last loader thread started for this group.
    spawned: Mutex<Option<(u64, u64)>>,
    /// Why the last answer was `Missing` or `Refused` (for the row).
    why: Mutex<Option<String>>,
}

impl Slot {
    const fn new() -> Slot {
        Slot {
            state: Mutex::new(GroupState::Untried),
            generation: AtomicU64::new(0),
            shown: AtomicU8::new(SHOWN_UNTRIED),
            hashes: AtomicU64::new(0),
            io_failures: Mutex::new((0, 0)),
            discards: AtomicU64::new(0),
            attempt: AtomicU64::new(0),
            spawned: Mutex::new(None),
            why: Mutex::new(None),
        }
    }
}

static SLOTS: [Slot; 4] = [const { Slot::new() }; 4];

fn index(g: GrammarGroup) -> usize {
    match g {
        GrammarGroup::Web => 0,
        GrammarGroup::Systems => 1,
        GrammarGroup::Scripting => 2,
        GrammarGroup::Data => 3,
    }
}

fn slot(g: GrammarGroup) -> &'static Slot {
    &SLOTS[index(g)]
}

/// The group of a component id (`grammars-web`, ...).
pub fn group_of(id: &str) -> Option<GrammarGroup> {
    GROUPS.into_iter().find(|g| g.id() == id)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- which threads may load

thread_local! {
    static MARKED: Cell<bool> = const { Cell::new(false) };
}

/// Called at the start of each `ferrum-syntax` worker (and of the loader thread): only a marked
/// thread may load a library.
pub fn mark_worker_thread() {
    MARKED.with(|m| m.set(true));
}

fn marked() -> bool {
    MARKED.with(Cell::get)
}

// ---------------------------------------------------------------- the platform

/// `-linux-<arch>.so` / `-windows-<arch>.dll`: the end of a grammar file name built for the running
/// target (`scripts/build-grammars.sh` names files `ferrum-grammars-<group>-<version>-<target>`,
/// target `linux-$(uname -m)`; the Windows release `windows-x86_64`). `None`: no grammar library is
/// ever loaded on this platform.
fn platform_suffix() -> Option<String> {
    let arch = std::env::consts::ARCH;
    if cfg!(target_os = "linux") {
        Some(format!("-linux-{arch}.so"))
    } else if cfg!(windows) {
        Some(format!("-windows-{arch}.dll"))
    } else {
        None
    }
}

/// Is `file` (a component file name) usable here? Only grammar libraries are bound to a platform:
/// a list for another OS or architecture (an aarch64 build given the x86_64 list) must never offer
/// or load one, so it is decided from the name the list carries before any byte is fetched.
pub fn file_for_this_platform(id: &str, file: &str) -> bool {
    if !id.starts_with("grammars-") {
        return true;
    }
    platform_suffix().is_some_and(|s| file.starts_with(&format!("ferrum-{id}-")) && file.ends_with(&s))
}

pub fn for_this_platform(e: &Entry) -> bool {
    file_for_this_platform(&e.id, &e.file)
}

// ---------------------------------------------------------------- removals pending at start

/// The store copies of these groups are being deleted at start-up (`.pending-removal`): never
/// loaded. Read once, on the first marked thread that loads (it reads a file).
static PENDING: OnceLock<Vec<String>> = OnceLock::new();
/// Groups installed again since the start: their recorded removal no longer applies.
static REINSTALLED: Mutex<Vec<GrammarGroup>> = Mutex::new(Vec::new());

fn store_copy_pending_removal(g: GrammarGroup) -> bool {
    let pending = PENDING.get_or_init(|| super::pending_removal().into_iter().filter(|(_, v)| v == VERSION).map(|(i, _)| i).collect());
    pending.iter().any(|i| i == g.id()) && !lock(&REINSTALLED).contains(&g)
}

// ---------------------------------------------------------------- the state machine

fn generation(s: &Slot) -> u64 {
    s.generation.load(Ordering::Acquire)
}

fn attempt(s: &Slot) -> u64 {
    s.attempt.load(Ordering::Acquire)
}

/// `Untried`, an answer of an older generation, or a failure of an older attempt.
fn needs_load(state: &GroupState, s: &Slot) -> bool {
    match state {
        GroupState::Untried => true,
        GroupState::Loaded(_) => false,
        GroupState::Missing(n) | GroupState::Refused(n) => *n != generation(s),
        GroupState::Failed { generation: g, attempt: a } => *g != generation(s) || *a != attempt(s),
    }
}

fn publish(s: &Slot, state: &GroupState, why: Option<String>) {
    let shown = match state {
        GroupState::Untried => SHOWN_UNTRIED,
        GroupState::Loaded(_) => SHOWN_LOADED,
        GroupState::Missing(_) => SHOWN_MISSING,
        GroupState::Refused(_) => SHOWN_REFUSED,
        GroupState::Failed { .. } => SHOWN_FAILED,
    };
    *lock(&s.why) = why;
    s.shown.store(shown, Ordering::Release);
}

/// `Ok(entry)` when the files must be looked at; `Err(reason)` for a `Missing` answer found
/// without touching any file.
fn usable_entry(g: GrammarGroup) -> Result<&'static Entry, String> {
    let e = entry(g.id()).ok_or_else(|| "this build of Ferrum has no component list for it".to_string())?;
    if !for_this_platform(e) {
        return Err(NOT_FOR_THIS_PLATFORM.to_lowercase());
    }
    Ok(e)
}

/// Every folder between the candidate and its root is a plain folder, never a link: `Ok(false)`
/// when one does not exist (the file cannot either). The install directory's candidate is
/// `<dir>/components/<id>/<file>`, the store's `<root>/<id>/<version>/<file>`. A link or a
/// non-folder refuses the candidate; any other error reading a folder may pass.
fn plain_folders(place: &str, path: &Path) -> Result<bool, Refusal> {
    let levels = if place == STORE { 3 } else { 2 };
    let mut dir = path.parent();
    for _ in 0..levels {
        let Some(d) = dir else { break };
        match std::fs::symlink_metadata(d) {
            Ok(m) if m.file_type().is_symlink() => return Err(Refusal::refused(format!("{} is a link", d.display()))),
            Ok(m) if !m.is_dir() => return Err(Refusal::refused(format!("{} is not a folder", d.display()))),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(Refusal::transient(format!("{}: {e}", d.display()))),
        }
        dir = d.parent();
    }
    Ok(true)
}

/// Scripted test mode only (`FERRUM_TEST_GRAMMAR_SWAP`): rename the named file over `path`
/// between the check and the load, to prove that what is loaded is the inode that was hashed.
/// Compiled into every build, like the component-list override, and reachable only in scripted
/// test mode (`--script`): in a normal run `script_mode()` is false and this returns at once.
fn test_swap(path: &Path) {
    if !super::script_mode() {
        return;
    }
    if let Some(swap) = std::env::var_os("FERRUM_TEST_GRAMMAR_SWAP").filter(|v| !v.is_empty())
        && let Err(e) = std::fs::rename(PathBuf::from(&swap), path)
    {
        log::warn!("FERRUM_TEST_GRAMMAR_SWAP: {e}");
    }
}

/// The symbol every library of the group exports: checked after a load, so a library that is not
/// the group's is never kept as its answer.
fn expected_symbol(g: GrammarGroup) -> &'static str {
    use ferrum_syntax::{GrammarKind as K, grammar_symbol};
    grammar_symbol(match g {
        GrammarGroup::Web => K::JavaScript,
        GrammarGroup::Systems => K::Rust,
        GrammarGroup::Scripting => K::Python,
        GrammarGroup::Data => K::Json,
    })
}

/// Scripted test mode only (`FERRUM_TEST_GRAMMAR_IO_FAIL=<n>`, `<id>:<n>` for one group, or
/// `<id>@<place>:<n>` for one group's copy in one place, `store` or `install`): the first `n` such
/// opens of the loader fail with an IO error. Compiled in, reachable only with `--script` (as
/// `test_swap`).
fn injected_io_failure(g: GrammarGroup, place: &str) -> bool {
    static USED: AtomicU64 = AtomicU64::new(0);
    if !super::script_mode() {
        return false;
    }
    let v = std::env::var("FERRUM_TEST_GRAMMAR_IO_FAIL").unwrap_or_default();
    let (only, n) = match v.split_once(':') {
        Some((id, n)) => (Some(id.to_string()), n),
        None => (None, v.as_str()),
    };
    let n = n.parse::<u64>().unwrap_or(0);
    let wanted = only.is_none_or(|w| match w.split_once('@') {
        Some((id, at)) => id == g.id() && (at == place || (at == "install" && place == super::INSTALL_DIR)),
        None => w == g.id(),
    });
    wanted && n > 0 && USED.fetch_add(1, Ordering::AcqRel) < n
}

/// Look at the candidates of `g` and load the first that verifies. Runs on a marked thread only,
/// with the group's mutex held. Logs once per group and generation (a kept answer is not looked
/// at again), and once per attempt for a failure that may pass (an attempt is a user action).
fn load_group(g: GrammarGroup, s: &Slot) -> (GroupState, Option<String>) {
    debug_assert!(marked(), "a grammar library is loaded on a marked thread only");
    debug_assert!(
        matches!(std::thread::current().name(), Some(SYNTAX_THREAD) | Some(LOADER_THREAD)),
        "a grammar library is loaded on a syntax worker or the loader thread, not on {:?}",
        std::thread::current().name()
    );
    let id = g.id();
    let gen_now = generation(s);
    let attempt_now = attempt(s);
    let e = match usable_entry(g) {
        Ok(e) => e,
        Err(why) => {
            log::info!("{id}: not loaded: {why}");
            return (GroupState::Missing(gen_now), Some(why));
        }
    };
    let skip_store = store_copy_pending_removal(g);
    let mut existed = false;
    let mut transient = false;
    // A library was loaded and given up: its descriptor is kept for life, so this answer must
    // never be tried again by a later open (each try would keep another descriptor).
    let mut discarded = false;
    let mut reasons: Vec<String> = Vec::new();
    // Why a library was discarded: shown before any other copy's read error.
    let mut discard_reasons: Vec<String> = Vec::new();
    for (place, path) in located(id) {
        if place == STORE && skip_store {
            log::info!("{id}: the copy in the store is being removed; it is not loaded");
            continue;
        }
        match plain_folders(place, &path) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(r) => {
                existed = true;
                transient |= r.transient;
                reasons.push(format!("the copy in the {place}: {}", r.text));
                continue;
            }
        }
        let opened = if injected_io_failure(g, place) { Err(VerifyError::Io("injected failure (test)".into())) } else { open_verified(&path, e) };
        if matches!(opened, Ok(_) | Err(VerifyError::Mismatch)) {
            s.hashes.fetch_add(1, Ordering::AcqRel);
        }
        let f = match opened {
            Ok(f) => f,
            Err(VerifyError::Missing) => continue,
            Err(err) => {
                existed = true;
                transient |= matches!(err, VerifyError::Io(_));
                reasons.push(format!("the copy in the {place}: {}", err.message()));
                continue;
            }
        };
        existed = true;
        if let Err(r) = grammar_native::check_file(&f) {
            transient |= r.transient;
            reasons.push(format!("the copy in the {place}: {}", r.text));
            continue;
        }
        test_swap(&path);
        // The `File` moves into the library and stays open for life (or is closed on a failure).
        let lib = match grammar_native::load_verified(f, &path) {
            Ok(lib) => lib,
            Err(r) => {
                transient |= r.transient;
                reasons.push(format!("the copy in the {place} could not be loaded: {}", r.text));
                continue;
            }
        };
        if lib.symbol(expected_symbol(g)).is_none() {
            lib.discard();
            s.discards.fetch_add(1, Ordering::AcqRel);
            discarded = true;
            discard_reasons.push(format!("the copy in the {place}: the loader returned another library"));
            continue;
        }
        // Windows opens by path: the folders are checked again while the verified handle is still
        // held (narrows the case of a folder replaced by a junction between the check and the load).
        #[cfg(windows)]
        if !matches!(plain_folders(place, &path), Ok(true)) {
            lib.discard();
            s.discards.fetch_add(1, Ordering::AcqRel);
            discarded = true;
            discard_reasons.push(format!("the copy in the {place}: a folder on its path changed during the load"));
            continue;
        }
        for r in discard_reasons.iter().chain(&reasons) {
            log::warn!("{id}: {r}");
        }
        log::info!("{id}: loaded from the {place}");
        return (GroupState::Loaded(lib), None);
    }
    // A discard is final and is the reason that matters: it comes first.
    discard_reasons.append(&mut reasons);
    let reasons = discard_reasons;
    if !existed {
        log::info!("{id}: not installed");
        return (GroupState::Missing(gen_now), None);
    }
    if transient && !discarded {
        {
            let mut io = lock(&s.io_failures);
            if io.0 != gen_now {
                *io = (gen_now, 0);
            }
            io.1 += 1;
        }
        for r in &reasons {
            log::warn!("{id}: {r} (tried again when a file of the group is opened, or from the Extensions view)");
        }
        return (GroupState::Failed { generation: gen_now, attempt: attempt_now }, reasons.into_iter().next());
    } else {
        for r in &reasons {
            log::warn!("{id}: {r}");
        }
    }
    (GroupState::Refused(gen_now), reasons.into_iter().next())
}

/// The language `symbol` of a loaded group.
fn language_of(state: &GroupState, symbol: &str) -> Option<tree_sitter::Language> {
    let GroupState::Loaded(lib) = state else { return None };
    let f = lib.symbol(symbol)?;
    // SAFETY: the export of a verified library (see `Lib::symbol`); it returns a pointer to a
    // static `TSLanguage` inside the library, which is never unloaded.
    let p = unsafe { f() };
    if p.is_null() {
        return None;
    }
    // SAFETY: a non-null `const TSLanguage *` from the grammar's own export. tree-sitter checks its
    // ABI version before use (ferrum-syntax refuses an unsupported one).
    Some(unsafe { tree_sitter::Language::from_raw(p.cast()) })
}

/// Start the one-shot loader thread for `g`, at most once per generation and attempt.
fn spawn_loader(g: GrammarGroup) {
    let s = slot(g);
    let mark = (generation(s), attempt(s));
    if lock(&s.spawned).replace(mark) == Some(mark) {
        return;
    }
    let spawned = std::thread::Builder::new().name(LOADER_THREAD.into()).spawn(move || {
        mark_worker_thread();
        let s = slot(g);
        let mut state = lock(&s.state);
        let mut did = false;
        if needs_load(&state, s) {
            let (next, why) = load_group(g, s);
            did = matches!(next, GroupState::Loaded(_));
            *state = next;
            publish(s, &state, why);
        }
        drop(state);
        // One wake per finished load, whatever it found.
        announce(did.then_some(g));
    });
    if let Err(e) = spawned {
        // A later request may try again.
        *lock(&s.spawned) = None;
        log::warn!("{}: could not start the thread that loads it: {e}", g.id());
    }
}

/// A load ended: `Some(g)` when it loaded `g` (any thread: a syntax worker or the loader thread),
/// which `take_loaded()` then reports; the wake hook is called once.
fn announce(loaded: Option<GrammarGroup>) {
    if let Some(g) = loaded {
        lock(&LOADED).push(g);
        ANY_LOADED.store(true, Ordering::Release);
    }
    WAKES.fetch_add(1, Ordering::AcqRel);
    let wake = lock(&WAKE).clone();
    if let Some(w) = wake {
        w();
    }
}

struct Source;

impl GrammarSource for Source {
    fn language(&self, group: GrammarGroup, symbol: &str) -> Option<tree_sitter::Language> {
        if symbol.is_empty() {
            return None;
        }
        let s = slot(group);
        if marked() {
            let mut state = lock(&s.state);
            if needs_load(&state, s) {
                let (next, why) = load_group(group, s);
                let did = matches!(next, GroupState::Loaded(_));
                *state = next;
                publish(s, &state, why);
                if did {
                    // The one signal of "a group became loaded" (for the grammar prompt). This document parses
                    // with it now; the reload skips documents that did not miss their grammar.
                    announce(Some(group));
                }
            }
            return language_of(&state, symbol);
        }
        // Any other thread (the UI thread among them) never waits and never touches a file.
        let mut state = match s.state.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        if !needs_load(&state, s) {
            return language_of(&state, symbol);
        }
        // Decided without a file (no entry, another platform): kept like any answer.
        if let Err(why) = usable_entry(group) {
            *state = GroupState::Missing(generation(s));
            publish(s, &state, Some(why));
            return None;
        }
        drop(state);
        spawn_loader(group);
        None
    }
}

/// Registers the source with `ferrum-syntax`. Call once, after `components::init`, before any
/// document is opened. Does nothing when the grammars are inside the binary.
pub fn install_source() {
    if cfg!(feature = "bundled-grammars") {
        return;
    }
    ferrum_syntax::set_grammar_source(Box::new(Source));
}

/// The group's files changed (installed, Install from File or Folder, removed): the next request
/// looks at them again. A loaded group stays loaded.
pub fn invalidate(group: GrammarGroup) {
    slot(group).generation.fetch_add(1, Ordering::AcqRel);
}

/// A document of `lang` was opened (or given that language): a group whose last try failed with
/// an error that may pass is tried again by the next request. An injection host (Markdown, HTML)
/// may hold blocks of any group: every failed group is. Only an attempt counter moves; nothing is
/// opened here (the UI thread calls it).
pub fn opened(lang: &ferrum_syntax::Language) {
    use ferrum_syntax::GrammarKind;
    let host = matches!(lang.grammar_kind(), GrammarKind::Markdown | GrammarKind::Html);
    for g in GROUPS {
        if (host || lang.group() == Some(g)) && slot(g).shown.load(Ordering::Acquire) == SHOWN_FAILED {
            slot(g).attempt.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Retry in the Extensions row of a group whose last try failed with an error that may pass: a new
/// attempt, on the one-shot loader thread (its end wakes the UI; a load is reported by
/// [`take_loaded`]).
pub fn retry(group: GrammarGroup) {
    let s = slot(group);
    if s.shown.load(Ordering::Acquire) != SHOWN_FAILED {
        return;
    }
    s.attempt.fetch_add(1, Ordering::AcqRel);
    spawn_loader(group);
}

/// The component list has a library of `group` for this platform: installing it can help.
pub fn installable(group: GrammarGroup) -> bool {
    usable_entry(group).is_ok()
}

/// Why the last answer was `Missing`, `Refused` or a failure (`None` when there is no reason).
pub fn reason(group: GrammarGroup) -> Option<String> {
    lock(&slot(group).why).clone()
}

/// Why the last try of the group failed with an error that may pass (`None` unless it did): the
/// row offers Retry.
pub fn failed(id: &str) -> Option<String> {
    let s = slot(group_of(id)?);
    if s.shown.load(Ordering::Acquire) != SHOWN_FAILED {
        return None;
    }
    Some(lock(&s.why).clone().unwrap_or_default())
}

/// The group was just installed: its store copy is no longer one being removed, and the next
/// request looks again.
pub fn installed(group: GrammarGroup) {
    {
        let mut r = lock(&REINSTALLED);
        if !r.contains(&group) {
            r.push(group);
        }
    }
    invalidate(group);
}

// ---------------------------------------------------------------- the wake after a one-shot load

static WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
static LOADED: Mutex<Vec<GrammarGroup>> = Mutex::new(Vec::new());
static ANY_LOADED: AtomicBool = AtomicBool::new(false);
/// How many times the wake hook was called (`/components/grammarWakes`).
static WAKES: AtomicU64 = AtomicU64::new(0);

/// The hook the loader thread calls once when it ends.
pub fn set_wake(f: Arc<dyn Fn() + Send + Sync>) {
    *lock(&WAKE) = Some(f);
}

/// How many times the wake hook was called (a finished load, whatever it found).
pub fn wakes() -> u64 {
    WAKES.load(Ordering::Acquire)
}

/// The groups loaded (by a syntax worker or the loader thread) since the last call (UI thread; no lock when there are none).
pub fn take_loaded() -> Vec<GrammarGroup> {
    if !ANY_LOADED.swap(false, Ordering::AcqRel) {
        return Vec::new();
    }
    std::mem::take(&mut *lock(&LOADED))
}

// ---------------------------------------------------------------- what the UI shows

/// `"untried"`, `"loaded"`, `"missing"` or `"refused"` (never locks). A failure that may pass reads
/// `"untried"`: it is not an answer ([`failed`] tells it apart).
pub fn state_name(group: GrammarGroup) -> &'static str {
    match slot(group).shown.load(Ordering::Acquire) {
        SHOWN_LOADED => "loaded",
        SHOWN_MISSING => "missing",
        SHOWN_REFUSED => "refused",
        _ => "untried",
    }
}

/// The row's text when the loader refused a file the scan found intact (a hash mismatch is the
/// scan's "Damaged"): `None` otherwise.
pub fn load_problem(id: &str) -> Option<String> {
    let g = group_of(id)?;
    let s = slot(g);
    if s.shown.load(Ordering::Acquire) != SHOWN_REFUSED {
        return None;
    }
    Some(match lock(&s.why).as_deref() {
        Some(why) => format!("Could not be loaded: {why}"),
        None => "Could not be loaded".to_string(),
    })
}

/// `/components/grammars`, `/components/grammarHashes`, `/components/grammarIoFailures` (in the
/// current generation) and `/components/grammarWakes`.
pub fn dump() -> Value {
    let per = |f: &dyn Fn(GrammarGroup) -> Value| -> Value { Value::Object(GROUPS.iter().map(|g| (g.id().to_string(), f(*g))).collect()) };
    json!({
        "grammars": per(&|g| json!(state_name(g))),
        "grammarHashes": per(&|g| json!(slot(g).hashes.load(Ordering::Acquire))),
        "grammarDiscards": per(&|g| json!(slot(g).discards.load(Ordering::Acquire))),
        "grammarFailed": per(&|g| json!(slot(g).shown.load(Ordering::Acquire) == SHOWN_FAILED)),
        "grammarIoFailures": per(&|g| {
            let s = slot(g);
            let io = *lock(&s.io_failures);
            json!(if io.0 == generation(s) { io.1 } else { 0 })
        }),
        "grammarWakes": WAKES.load(Ordering::Acquire),
    })
}

/// Scripted test mode, Linux: `[inode, path]` of every mapping of a grammar library in this
/// process (`/proc/self/maps`).
#[cfg(target_os = "linux")]
pub fn mappings() -> Value {
    let text = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut out: Vec<(u64, String)> = Vec::new();
    for line in text.lines().filter(|l| l.contains("ferrum-grammars-")) {
        let mut f = line.split_whitespace();
        let inode = f.nth(4).and_then(|i| i.parse::<u64>().ok()).unwrap_or(0);
        let path = f.collect::<Vec<_>>().join(" ");
        if !out.iter().any(|(i, p)| *i == inode && *p == path) {
            out.push((inode, path));
        }
    }
    json!(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grammar_file_of_another_platform_is_not_usable() {
        let arch = std::env::consts::ARCH;
        let other = if arch == "x86_64" { "aarch64" } else { "x86_64" };
        let (os, ext, other_os, other_ext) = if cfg!(windows) { ("windows", "dll", "linux", "so") } else { ("linux", "so", "windows", "dll") };
        let ok = format!("ferrum-grammars-web-0.1.0-{os}-{arch}.{ext}");
        assert_eq!(file_for_this_platform("grammars-web", &ok), cfg!(any(target_os = "linux", windows)));
        assert!(!file_for_this_platform("grammars-web", &format!("ferrum-grammars-web-0.1.0-{os}-{other}.{ext}")));
        assert!(!file_for_this_platform("grammars-web", &format!("ferrum-grammars-web-0.1.0-{other_os}-{arch}.{other_ext}")));
        assert!(!file_for_this_platform("grammars-web", &format!("ferrum-grammars-data-0.1.0-{os}-{arch}.{ext}")), "another group's file");
        assert!(!file_for_this_platform("grammars-web", "ferrum-grammars-web-0.1.0-x86_64.so"), "no target in the name");
        assert!(file_for_this_platform("symbols-font", "SymbolsNerdFontMono-Regular.ttf"), "only grammars are bound to a platform");
    }

    #[test]
    fn group_ids_round_trip() {
        for g in GROUPS {
            assert_eq!(group_of(g.id()), Some(g));
        }
        assert_eq!(group_of("symbols-font"), None);
    }

    /// A folder that cannot be read (here: one without search permission) may pass; a link or a
    /// file in place of a folder is refused.
    #[cfg(unix)]
    #[test]
    fn a_folder_error_passes_and_a_link_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("c");
        let file = root.join("grammars-web").join("0.1.0").join("x.so");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        assert!(matches!(plain_folders(STORE, &file), Ok(true)));
        let shut = root.join("grammars-web");
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = plain_folders(STORE, &file);
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root reads any folder: nothing to check then.
        if !ferrum_platform::private::owned_by_me(&std::fs::metadata("/").unwrap()) {
            assert!(matches!(r, Err(Refusal { transient: true, .. })), "{r:?}");
        }
        let other = d.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&other, file.parent().unwrap()).unwrap();
        assert!(matches!(plain_folders(STORE, &file), Err(Refusal { transient: false, .. })));
    }
}
