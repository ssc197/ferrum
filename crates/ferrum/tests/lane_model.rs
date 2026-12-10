//! Model / property test of the save pipeline ("Document operation
//! lane", "Effects seam"). It runs the PRODUCTION code: the real `Workbench`
//! (its file-operation logic: preparing a save, auto-save skip rules, conflict questions,
//! close, quit, cancel, moves, deletes, modals), the real `DocStore` (lanes, landing a write,
//! adopting its stamp) and the real `Journal` (proofs, removals, recovery in the loader) —
//! on simulated effects (`docs::effects::Sim`): an in-memory file system with identities,
//! and a queue of worker jobs this test runs in the order it chooses, letting "another
//! program" act between any two file-system operations of a job, injecting failures and
//! killing the process at any operation. Nothing the application decides is re-implemented
//! here: the test only plays the user, the other programs, the scheduler — and judges.
//!
//! What is simulated (and therefore NOT covered here): the file watcher (the test delivers
//! its events through `Workbench::doc_fs_events`), the format-on-save language server (the
//! test holds the save in its Prepare phase and resumes it with or without edits), the
//! explorer's and the language server's move executors (the test uses the script executor
//! of `request_move` / `request_delete`; all three share the move book and the lanes), the
//! journal's startup scan (recovery runs in the loader when the files are opened again),
//! remote documents (covered by `tests/remote.rs` and the remote kill harness).
//!
//! Invariants (`LANE_MODEL_SKIP=a,c,...` switches some off to demonstrate a defect):
//! (a) at rest every clean document's file holds exactly its text, the stamp the document
//!     believes is the file's real stamp, and "changed on disk" is flagged exactly when the
//!     believed stamp is not the real one; a deleted file is marked deleted;
//! (b) a buffer's text is replaced only by the user's edits, by a Revert / Reload press for
//!     exactly that text, or by an external change of a document without unsaved changes;
//! (c) the application creates / replaces / rewrites / renames / removes a file only as the
//!     user's intents imply: a save writes only the document's path, and replaces only
//!     bytes the user saw (loaded, saved, shown clean) or chose to overwrite; a rename moves
//!     only the file the user named; a delete removes only what was confirmed;
//! (d) every explicit Save / Revert press runs or the user is told;
//! (e) a cancelled operation has no effect that lands later; "not saved" is never said about
//!     a save whose text is on disk;
//! (f) nothing leaks: no temp file, no `.ferrum-kept`, no lane, no move, no held save;
//! (g) after a kill at any point, unsaved work that was durable in the journal is offered
//!     again (restored, or as a copy) when the file is opened;
//! (h) "changed on disk" is never said when no other program changed the file;
//! (i) typing is never swallowed by a dialog the user did not ask for;
//! (q) after a quit the user decided, no document is offered again.
//!
//! `LANE_MODEL_CASES` (default 100000), `LANE_MODEL_SEED`, `LANE_MODEL_ONE=<case seed>` (one
//! case, verbose), `LANE_MODEL_THREADS`. A failure prints the case seed and the shrunk steps
//! in words. `LANE_MODEL_COLLECT=1`: do not stop at the first failure — every failing case is
//! recorded and one per distinct error class is shrunk (`LANE_MODEL_START`: first case index;
//! `LANE_MODEL_OUT`: a file the report is appended to; `LANE_MODEL_NO_SHRINK=1`). The test
//! fails if any case failed. `LANE_MODEL_STRICT_READ=1`: no excuse for a failed re-read.
#![cfg(unix)]
#![allow(clippy::collapsible_if, clippy::too_many_arguments, clippy::type_complexity)]

use ferrum::docs::DocId;
use ferrum::docs::effects::Sim;
use ferrum::docs::lane::MoveExec;
use ferrum::host::HostPath;
use ferrum::workbench::{ModelMode, OpenOptions, StartOptions, Workbench};
use ferrum_gfx::{Event, Headless, Key, Modifiers, TextConfig};
use ferrum_platform::vfs::mem::{Change, ChangeKind, MemFs, OpKind, Verdict};
use ferrum_workspace::{FsEvent, FsEventKind};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ------------------------------------------------------------------------------ random

#[derive(Clone)]
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
}

// ------------------------------------------------------------------------------ steps

/// What happens inside a worker job while it runs: at its `at`-th file-system operation
/// another program acts, an operation fails, or the process dies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct Plan {
    ext: Option<(u8, u8)>,
    fail: Option<(u8, u8)>,
    crash: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Type,
    Undo,
    Redo,
    Save,
    SaveAll,
    /// The auto-save timer / trigger (`Workbench::autosave`).
    AutoSave,
    /// The window loses focus (auto-save `onFocusChange`; the journal flushes).
    FocusLost,
    Revert,
    Cancel,
    /// Rename the active document's file through Ferrum to name #.
    Rename(u8),
    /// Rename the file named #1 to name #2 through Ferrum (any file of the folder).
    RenameOther(u8, u8),
    /// Rename the folder of the open documents through Ferrum.
    RenameFolder,
    /// Delete the active document's file through Ferrum (the confirmation was given).
    Delete,
    /// Delete the folder of the open documents through Ferrum.
    DeleteFolder,
    /// Save As to name # (our own confirmation dialog asks when a file is there).
    SaveAs(u8),
    Close,
    Quit,
    /// Answer the front dialog with button #.
    Answer(u8),
    /// Run worker job # (see [`Plan`]).
    Job(u8, Plan),
    /// The UI thread wakes: completions are delivered.
    Deliver,
    /// One file-watcher event is delivered.
    Watch,
    /// Another program acts on name # (kind: write / replace / move away + new / delete / ...).
    Ext(u8, u8),
    /// From now on a save's Prepare phase waits for format on save.
    Hold,
    /// The formatter answers (0: no edits, 1: edits, 2: it failed / timed out).
    Format(u8),
    /// Activate the other open document.
    Switch,
    /// The journal's flush timer fires (and what it wrote becomes durable).
    Flush,
    /// The quit-wait timer fires.
    QuitTimer,
    /// The process is killed.
    Crash,
}

const NAMES: [&str; 6] = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"];

fn words(s: &Step) -> String {
    match *s {
        Step::Type => "the user types a character".into(),
        Step::Undo => "the user presses Undo".into(),
        Step::Redo => "the user presses Redo".into(),
        Step::Save => "the user presses Save".into(),
        Step::SaveAll => "the user chooses Save All".into(),
        Step::AutoSave => "auto-save triggers".into(),
        Step::FocusLost => "the window loses focus".into(),
        Step::Revert => "the user chooses Revert File".into(),
        Step::Cancel => "the user chooses Cancel Pending File Operations".into(),
        Step::Rename(n) => format!("the user renames the active document's file to {} through Ferrum", NAMES[n as usize % NAMES.len()]),
        Step::RenameOther(a, b) => format!("the user renames {} to {} through Ferrum", NAMES[a as usize % NAMES.len()], NAMES[b as usize % NAMES.len()]),
        Step::RenameFolder => "the user renames the documents' folder through Ferrum".into(),
        Step::Delete => "the user deletes the active document's file through Ferrum (confirmed)".into(),
        Step::DeleteFolder => "the user deletes the documents' folder through Ferrum (confirmed)".into(),
        Step::SaveAs(n) => format!("the user chooses Save As {}", NAMES[n as usize % NAMES.len()]),
        Step::Close => "the user closes the active editor".into(),
        Step::Quit => "the user quits".into(),
        Step::Answer(b) => format!("the user answers the dialog with its button #{b} (modulo the buttons)"),
        Step::Job(k, p) => {
            let mut s = format!("worker job #{k} (modulo the waiting jobs) runs");
            if let Some((at, kind)) = p.ext {
                s.push_str(&format!("; at its file operation {at} another program does '{}' to the document's file", ext_words(kind)));
            }
            if let Some((at, kind)) = p.fail {
                s.push_str(&format!("; its file operation {at} fails ({:?})", fail_kind(kind)));
            }
            if let Some(at) = p.crash {
                s.push_str(&format!("; the process is killed at its file operation {at}"));
            }
            s
        }
        Step::Deliver => "the UI thread wakes (completions are delivered)".into(),
        Step::Watch => "a file-watcher event is delivered".into(),
        Step::Ext(n, k) => format!("another program does '{}' to {}", ext_words(k), if (n as usize) < NAMES.len() { NAMES[n as usize] } else { "the open document's file" }),
        Step::Hold => "format on save is slow from now on (saves wait in their Prepare phase)".into(),
        Step::Format(k) => format!("the formatter answers a waiting save ({})", ["no edits", "with edits", "it failed / timed out"][k as usize % 3]),
        Step::Switch => "the user activates the other open editor".into(),
        Step::Flush => "the journal's flush timer fires".into(),
        Step::QuitTimer => "the quit-wait timer fires".into(),
        Step::Crash => "the process is killed".into(),
    }
}

fn ext_words(k: u8) -> &'static str {
    ["write in place", "replace by a new file", "move away and create a new file", "delete", "move away", "make read-only", "make writable", "write in place"][k as usize % 8]
}

fn fail_kind(k: u8) -> std::io::ErrorKind {
    use std::io::ErrorKind as K;
    [K::PermissionDenied, K::StorageFull, K::NotFound, K::Other][k as usize % 4]
}

fn gen_steps(r: &mut Rng) -> Vec<Step> {
    let n = 10 + r.below(14) as usize;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        let s = match r.below(100) {
            0..=13 => Step::Type,
            14..=16 => Step::Undo,
            17 => Step::Redo,
            18..=26 => Step::Save,
            27 => Step::SaveAll,
            28..=30 => Step::AutoSave,
            31 => Step::FocusLost,
            32..=35 => Step::Revert,
            36..=37 => Step::Cancel,
            38..=39 => Step::Rename(r.below(6) as u8),
            40 => Step::RenameOther(r.below(6) as u8, r.below(6) as u8),
            41 => Step::RenameFolder,
            42..=43 => Step::Delete,
            44 => Step::DeleteFolder,
            45..=46 => Step::SaveAs(r.below(6) as u8),
            47..=48 => Step::Close,
            49 => Step::Quit,
            50..=56 => Step::Answer(r.below(3) as u8),
            57..=71 => {
                let mut p = Plan::default();
                match r.below(10) {
                    0..=2 => p.ext = Some((r.below(12) as u8, r.below(8) as u8)),
                    3 => p.fail = Some((r.below(12) as u8, r.below(4) as u8)),
                    4 if r.chance(30) => p.crash = Some(r.below(12) as u8),
                    _ => {}
                }
                Step::Job(r.below(3) as u8, p)
            }
            72..=80 => Step::Deliver,
            81..=85 => Step::Watch,
            86..=92 => Step::Ext(r.below(14) as u8, r.below(8) as u8),
            93 => Step::Hold,
            94..=95 => Step::Format(r.below(3) as u8),
            96 => Step::Switch,
            97 => Step::Flush,
            98 => Step::QuitTimer,
            _ => {
                if r.chance(40) {
                    Step::Crash
                } else {
                    Step::Flush
                }
            }
        };
        v.push(s);
    }
    v
}

// ------------------------------------------------------------------------------ the world

/// What the test knows about one open document (the USER's view of it — never read back
/// from the application except its id).
struct MDoc {
    id: DocId,
    /// Paths a save of this document may write: where the user opened it, renamed it to,
    /// or chose to Save As.
    targets: HashSet<PathBuf>,
    /// File contents the user has seen as this document's (loaded, saved, shown clean).
    known: HashSet<Vec<u8>>,
    /// File contents the user chose to overwrite.
    allowed: HashSet<Vec<u8>>,
    /// The buffer text a Revert / Reload press was made for.
    press: Option<String>,
    /// Revert File was pressed for this text (with unsaved changes) and has not landed, been
    /// refused (told) or been overtaken by an edit yet: (the text, toasts + dialogs then).
    /// (And the file it was pressed for: a Revert that LANDED with exactly the pressed text —
    /// the file held it, e.g. after a write in place that failed half-way and wrote it all —
    /// leaves that text, which a later save may write.)
    reverting: Option<(Vec<u8>, u64, Option<PathBuf>)>,
    /// An explicit Save / Revert whose outcome the user has not seen yet (toast + modal count at the press).
    owed: Option<(&'static str, u64)>,
    /// The buffer's texts since that press: a save that wrote one of them ran for it.
    owed_texts: Vec<Vec<u8>>,
    /// Another program changed the file since the document last agreed with it.
    ext_changed: bool,
    /// Several Save As were asked for while one was still waiting: the names they find
    /// taken were taken by the user's own earlier Save As — not judged by (h).
    h_exempt: bool,
    /// Buffer texts since the last durable journal flush (the first: at the flush), if the
    /// document had unsaved changes then.
    hist: Option<Vec<String>>,
    last_text: String,
    /// Save As targets the user chose that have not been written yet.
    save_as: Vec<PathBuf>,
    last_path: Option<PathBuf>,
    was_dirty: bool,
    closed: bool,
    /// The user answered Don't Save / confirmed a delete: its unsaved text may go.
    discarded: bool,
    /// The user answered Don't Save / Quit Anyway / Replace about it (never taken back by a
    /// delete that failed or was cancelled).
    dont_save: bool,
}

struct JobMeta {
    name: &'static str,
    /// Started while Revert File was pending for these documents' texts: a save among them
    /// was pressed AFTER the Revert and must not write the text the user asked to revert.
    after_revert: Vec<(DocId, Vec<u8>)>,
    /// The user was told this operation is cancelled: it must not change a document's file.
    no_land: bool,
}

struct MoveReq {
    from: PathBuf,
    to: PathBuf,
    /// The file at `from` when the user asked (None: nothing there).
    ino: Option<u64>,
    /// Toasts + dialogs when the user asked: (d) it is performed, or the user is told.
    told: u64,
    done: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Skip {
    a: bool,
    believed: bool,
    b: bool,
    c: bool,
    d: bool,
    e: bool,
    f: bool,
    g: bool,
    h: bool,
    i: bool,
    q: bool,
}

impl Skip {
    fn from_env() -> Skip {
        let v = std::env::var("LANE_MODEL_SKIP").unwrap_or_default();
        let has = |k: &str| v.split(',').any(|x| x.trim() == k);
        Skip { a: has("a"), believed: has("believed"), b: has("b"), c: has("c"), d: has("d"), e: has("e"), f: has("f"), g: has("g"), h: has("h"), i: has("i"), q: has("q") }
    }
}

struct World {
    wb: Option<Workbench>,
    sim: Arc<Sim>,
    jroot: PathBuf,
    dir: PathBuf,
    docs: Vec<MDoc>,
    watch: VecDeque<FsEvent>,
    jobs: Vec<JobMeta>,
    moves: Vec<MoveReq>,
    deletes: Vec<PathBuf>,
    reads: Arc<Mutex<Vec<(PathBuf, Vec<u8>)>>>,
    ext_n: u32,
    type_n: u32,
    /// Documents whose save landed on disk in a job whose completion is not delivered yet.
    landed: HashSet<DocId>,
    modal_seen: u64,
    last_modal: Option<String>,
    final_newline: bool,
    quitting: bool,
    over: bool,
    pending_error: Option<String>,
    /// A failure was injected into the removal of a temp file (or the process died): one may be left.
    temp_may_stay: Arc<std::sync::atomic::AtomicBool>,
    /// Files whose re-read failed (an injected failure) with no relevant event since — a
    /// watcher event for that file, the window regaining focus, a Save / Revert of its
    /// document: the documented limit applies to THAT document only (the change stays
    /// unobserved until such an event retries the read). `LANE_MODEL_STRICT_READ=1`: no excuse.
    read_failed: HashSet<PathBuf>,
    /// Failed re-reads whose completion the application has not received yet (the next wake
    /// delivers it): a relevant event before that cannot retry what it does not know about.
    read_failed_new: HashSet<PathBuf>,
    /// The path of the operation a failure was injected into (set by the job hook).
    failed_op: Arc<Mutex<Option<PathBuf>>>,
    /// "Delete failed" notifications seen so far.
    delete_failures: usize,
    /// Journal folder (the key of a path) -> the documents that have had to do with that path.
    dir_docs: std::collections::HashMap<String, HashSet<DocId>>,
    skip: Skip,
    verbose: bool,
}

static CASE_DIR: AtomicU64 = AtomicU64::new(0);

fn key(c: char) -> Event {
    Event::KeyDown { key: Key::Char(c), mods: Modifiers::NONE, text: Some(c.to_string()), repeat: false }
}

fn is_temp(p: &Path) -> bool {
    p.file_name().is_some_and(|n| {
        let n = n.to_string_lossy();
        n.starts_with('.') && n.contains(".ferrum-save-")
    })
}

fn new_workbench(h: &mut Headless, sim: &Arc<Sim>, jroot: &Path) -> Workbench {
    let start = StartOptions { headless: true, test_mode: true, model: Some(ModelMode { effects: sim.clone(), journal_root: jroot.to_path_buf() }), ..Default::default() };
    let waker: ferrum::workbench::Waker = Arc::new(|| {});
    let mut wb = Workbench::new(start, waker, h.cx());
    let cfg = ferrum::journal::Config { enabled: true, interval: Duration::from_millis(100), max_doc_bytes: 64 << 20, max_total_bytes: 1 << 30 };
    wb.journal.configure(cfg, &mut wb.docs);
    // Every removal of recovery data is recorded with the proof it went on.
    *wb.journal.stats.removals.lock().unwrap() = Some(Vec::new());
    wb.editor.auto_save = "off".into();
    wb.editor.trim_trailing_whitespace = false;
    wb.editor.insert_final_newline = false;
    wb
}

impl World {
    fn new(h: &mut Headless, seed: u64, state: &Path, skip: Skip, verbose: bool) -> World {
        let mut r = Rng(seed ^ 0x51ed_270b);
        let sim = Arc::new(Sim::new());
        let fs = &sim.fs;
        let variant = r.below(10);
        // 0-5: one document /w/a.txt; 6: two documents; 7-8: two documents in a folder
        // /w/s; 9: a hard-linked file.
        let dir = if matches!(variant, 7 | 8) { PathBuf::from("/w/s") } else { PathBuf::from("/w") };
        fs.ext_mkdir(&dir);
        let mut open = vec![dir.join("a.txt")];
        fs.ext_write(&open[0], b"base a\n");
        if matches!(variant, 6..=8) {
            open.push(dir.join("b.txt"));
            fs.ext_write(&open[1], b"base b\n");
        }
        if variant == 9 {
            fs.ext_hard_link(&open[0], &dir.join("link-of-a"));
        }
        if r.chance(25) {
            fs.ext_write(&dir.join("c.txt"), b"someone's c\n");
        }
        fs.take_log();
        let jroot = state.join(format!("j{}", CASE_DIR.fetch_add(1, Ordering::Relaxed)));
        let mut wb = new_workbench(h, &sim, &jroot);
        let final_newline = r.chance(15);
        wb.editor.insert_final_newline = final_newline;
        if r.chance(15) {
            wb.editor.auto_save = "onFocusChange".into();
        }
        let mut w = World {
            wb: Some(wb),
            sim,
            jroot,
            dir,
            docs: Vec::new(),
            watch: VecDeque::new(),
            jobs: Vec::new(),
            moves: Vec::new(),
            deletes: Vec::new(),
            reads: Arc::new(Mutex::new(Vec::new())),
            ext_n: 0,
            type_n: 0,
            landed: HashSet::new(),
            modal_seen: 0,
            last_modal: None,
            final_newline,
            quitting: false,
            over: false,
            pending_error: None,
            temp_may_stay: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            read_failed: HashSet::new(),
            read_failed_new: HashSet::new(),
            failed_op: Arc::new(Mutex::new(None)),
            delete_failures: 0,
            dir_docs: Default::default(),
            skip,
            verbose,
        };
        for p in open {
            w.open(h, &p);
        }
        w
    }

    fn wb(&mut self) -> &mut Workbench {
        self.wb.as_mut().expect("the workbench is running")
    }

    fn fs(&self) -> &MemFs {
        &self.sim.fs
    }

    /// Open `p` in an editor and let its load land.
    fn open(&mut self, h: &mut Headless, p: &Path) {
        self.wb().open_file(h.cx(), p, OpenOptions::default());
        self.sync_jobs();
        while !self.jobs.is_empty() {
            self.run_job(h, 0, Plan::default());
        }
        self.wb().on_wake(h.cx());
        self.sync_jobs();
        let Some(id) = self.wb().docs.by_path(p) else { return };
        let text = self.text(id);
        let dirty = self.wb().docs.get(id).is_some_and(|d| d.is_dirty());
        let mut known: HashSet<Vec<u8>> = self.reads.lock().unwrap().drain(..).filter(|(q, _)| q == p).map(|x| x.1).collect();
        if !dirty {
            known.insert(text.clone().into_bytes());
        }
        self.docs.push(MDoc {
            id,
            targets: [p.to_path_buf()].into_iter().collect(),
            known,
            allowed: HashSet::new(),
            press: None,
            reverting: None,
            owed: None,
            owed_texts: Vec::new(),
            ext_changed: false,
            h_exempt: false,
            hist: None,
            last_text: text,
            save_as: Vec::new(),
            last_path: Some(p.to_path_buf()),
            was_dirty: dirty,
            closed: false,
            discarded: false,
            dont_save: false,
        });
    }

    fn text(&mut self, id: DocId) -> String {
        self.wb().docs.get(id).map(|d| d.buffer.text()).unwrap_or_default()
    }

    fn active(&mut self) -> Option<usize> {
        let id = self.wb().active_doc_id()?;
        self.docs.iter().position(|d| d.id == id && !d.closed)
    }

    fn doc_path(&mut self, id: DocId) -> Option<PathBuf> {
        self.wb().docs.get(id).and_then(|d| d.path().map(Path::to_path_buf))
    }

    fn told(&mut self) -> u64 {
        self.wb().toasts.version() + self.modal_seen
    }

    /// New jobs the application queued get their bookkeeping entry.
    fn sync_jobs(&mut self) {
        let names = self.sim.pending();
        let after_revert: Vec<(DocId, Vec<u8>)> = self.docs.iter().filter_map(|d| d.reverting.as_ref().map(|r| (d.id, r.0.clone()))).collect();
        for n in names.into_iter().skip(self.jobs.len()) {
            self.jobs.push(JobMeta { name: n, no_land: false, after_revert: after_revert.clone() });
        }
    }

    fn note_modal(&mut self) {
        let now = self.wb().modal.as_ref().map(|m| m.message.clone());
        if now != self.last_modal {
            if now.is_some() {
                self.modal_seen += 1;
            }
            self.last_modal = now;
        }
    }

    /// Another program acts on `p`.
    fn ext(&mut self, p: &Path, kind: u8) {
        ext_act(&self.sim.fs, p, kind, &mut self.ext_n);
    }

    /// Run job `k` with what happens during it.
    fn run_job(&mut self, _h: &mut Headless, k: usize, plan: Plan) -> bool {
        let Some((_, job)) = self.sim.take(k) else { return false };
        let meta = self.jobs.remove(k);
        // The document files another program may touch during the job: the open documents'.
        let ids: Vec<DocId> = self.docs.iter().filter(|d| !d.closed).map(|d| d.id).collect();
        let paths: Vec<PathBuf> = ids.into_iter().filter_map(|id| self.doc_path(id)).collect();
        let reads = self.reads.clone();
        let mut n = 0u8;
        let mut done_ext = false;
        let verbose = self.verbose;
        let may_stay = self.temp_may_stay.clone();
        let failed_op = self.failed_op.clone();
        *failed_op.lock().unwrap() = None;
        let mut ext_n = self.ext_n + 1000;
        self.sim.fs.set_hook(Some(Box::new(move |fs, op| {
            let at = n;
            n = n.saturating_add(1);
            if verbose {
                eprintln!("      file operation {at}: {:?} {}{}", op.kind, op.path.display(), op.to.as_ref().map(|t| format!(" -> {}", t.display())).unwrap_or_default());
            }
            if op.kind == OpKind::Read
                && let Some(b) = fs.read(&op.path)
            {
                reads.lock().unwrap().push((op.path.clone(), b));
            }
            if plan.crash == Some(at) {
                may_stay.store(true, Ordering::Relaxed);
                return Verdict::Crash;
            }
            // Another program acts before this operation — except in the one window the save
            // cannot close (between its last look at the target and the
            // rename over it / the truncation in place there is no compare-and-replace
            // primitive): there it acts right AFTER, i.e. before the next operation.
            if let Some((when, kind)) = plan.ext
                && when <= at
                && !done_ext
                && !matches!(op.kind, OpKind::Replace | OpKind::SetLen | OpKind::Write)
                && let Some(p) = paths.first()
            {
                done_ext = true;
                ext_act(fs, p, kind, &mut ext_n);
            }
            // (A stat answering "not found" is the file system saying the file is gone, not a
            // failure: injecting it would be a lie about the world, not a fault.)
            if let Some((when, kind)) = plan.fail
                && when == at
                && !(fail_kind(kind) == std::io::ErrorKind::NotFound && matches!(op.kind, OpKind::Stat | OpKind::Lstat))
            {
                if op.kind == OpKind::Remove && is_temp(&op.path) {
                    may_stay.store(true, Ordering::Relaxed);
                }
                *failed_op.lock().unwrap() = Some(op.path.clone());
                return Verdict::Fail(fail_kind(kind));
            }
            Verdict::Go
        })));
        job();
        self.sim.fs.set_hook(None);
        if meta.name == "ferrum-load"
            && let Some(p) = self.failed_op.lock().unwrap().take()
        {
            self.read_failed_new.insert(p);
        }
        self.ext_n += 1;
        let crashed = self.sim.fs.crashed();
        let _ = self.drain_log(Some(&meta));
        crashed
    }

    /// The changes since the last look: audited (invariants c, e), turned into watcher
    /// events for the files of open documents.
    fn drain_log(&mut self, job: Option<&JobMeta>) -> Result<(), String> {
        let changes = self.sim.fs.take_log();
        let mut err = Ok(());
        // Where each open document is bound now (also after a delete took the path out of
        // what a save may write).
        let bound: Vec<Option<PathBuf>> = match self.wb.as_ref() {
            Some(wb) => self.docs.iter().map(|d| wb.docs.get(d.id).and_then(|x| x.path().map(Path::to_path_buf))).collect(),
            None => vec![None; self.docs.len()],
        };
        // ... and the names the renames the user asked for give it (also while a delete the
        // user asked for — and may still cancel — took them out of what a save may write:
        // a change to the renamed file then is a change of the document's file).
        let on_way: Vec<Vec<PathBuf>> = if self.wb.is_some() { (0..self.docs.len()).map(|i| self.doc_names(i)).collect() } else { vec![Vec::new(); self.docs.len()] };
        for c in changes {
            if c.app {
                if let Err(e) = self.audit(&c, job) {
                    if err.is_ok() {
                        err = Err(e);
                    }
                }
            } else {
                for (i, d) in self.docs.iter_mut().enumerate().filter(|(_, d)| !d.closed) {
                    let hit = |p: &PathBuf| d.targets.contains(p) || bound[i].as_ref().is_some_and(|b| b.starts_with(p)) || on_way[i].iter().any(|n| n.starts_with(p));
                    if hit(&c.path) || c.from.as_ref().is_some_and(hit) {
                        d.ext_changed = true;
                    }
                }
            }
            // The watcher reports every change of a watched file (also our own writes).
            for p in [Some(&c.path), c.from.as_ref()].into_iter().flatten() {
                if is_temp(p) {
                    continue;
                }
                let gone = !self.sim.fs.exists(p);
                self.watch.push_back(FsEvent { path: p.clone(), kind: if gone { FsEventKind::Removed } else { FsEventKind::Modified } });
            }
        }
        if let Err(e) = &err {
            self.pending_error.get_or_insert(e.clone());
        }
        err
    }

    /// Invariants (c) and (e) for one change the application made.
    fn audit(&mut self, c: &Change, job: Option<&JobMeta>) -> Result<(), String> {
        let temp = is_temp(&c.path);
        let from_temp = c.from.as_deref().is_some_and(is_temp);
        // Whose save is it: a document that may write this path — first one bound to it (two
        // documents can both be allowed a name while a rename between them is pending).
        let may = |d: &MDoc| !d.closed && d.targets.contains(&c.path);
        let bound = self.wb.as_ref().and_then(|wb| self.docs.iter().position(|d| may(d) && wb.docs.get(d.id).and_then(|x| x.path()) == Some(c.path.as_path())));
        let who = bound.or_else(|| self.docs.iter().position(may));
        match c.kind {
            ChangeKind::Create if temp => Ok(()),
            ChangeKind::Remove if temp => Ok(()),
            ChangeKind::Remove => {
                if self.skip.c || self.deletes.iter().any(|d| c.path.starts_with(d)) {
                    Ok(())
                } else {
                    Err(format!("(c) the application removed {} — nobody asked for that", c.path.display()))
                }
            }
            // The user's rename / move.
            ChangeKind::Rename | ChangeKind::Replace if !from_temp => {
                let from = c.from.clone().unwrap_or_default();
                let direct = self.moves.iter().any(|m| m.from == from && m.to == c.path);
                // (d) the renames this performs: the one asked for, or the whole chain it
                // composes.
                // The requests ON THE WAY from the old name to the new one (a -> b, b -> c for
                // a rename a -> c), found from the end backwards.
                let to = c.path.clone();
                let mut on_way: Vec<usize> = Vec::new();
                let mut at = to.clone();
                for _ in 0..self.moves.len() {
                    if at == from {
                        break;
                    }
                    match (0..self.moves.len()).rev().find(|&k| !self.moves[k].done && self.moves[k].to == at && !on_way.contains(&k)) {
                        Some(k) => {
                            on_way.push(k);
                            at = self.moves[k].from.clone();
                        }
                        None => break,
                    }
                }
                if at == from {
                    for k in on_way {
                        // (The same request made twice is done once.)
                        let (f, t) = (self.moves[k].from.clone(), self.moves[k].to.clone());
                        for m in self.moves.iter_mut().filter(|m| m.from == f && m.to == t) {
                            m.done = true;
                        }
                    }
                }
                // a -> b then b -> c composes to a -> c only when the second request named
                // the document being moved: nothing else was at `b` when the user asked.
                let composed = {
                    let mut names = vec![from.clone()];
                    for _ in 0..self.moves.len() {
                        for m in &self.moves {
                            if names.contains(&m.from) && (m.from == from || m.ino.is_none()) && !names.contains(&m.to) {
                                names.push(m.to.clone());
                            }
                        }
                    }
                    names.contains(&c.path)
                };
                if c.kind == ChangeKind::Replace && !self.skip.c {
                    return Err(format!("(c) a rename through Ferrum replaced the existing file {}", c.path.display()));
                }
                if !(direct || composed || self.skip.c) {
                    return Err(format!("(c) the application renamed {} to {} — the user never asked for that rename", from.display(), c.path.display()));
                }
                // A document bound to the name the file was moved TO (the editor of a file
                // deleted before) now has another file at its path: the user's own doing
                // counts as a change of its file.
                let at_target: Vec<DocId> = match self.wb.as_ref() {
                    Some(wb) => self.docs.iter().filter(|d| wb.docs.get(d.id).and_then(|x| x.path()).is_some_and(|p| p.starts_with(&c.path)) || d.save_as.iter().any(|t| t.starts_with(&c.path))).map(|d| d.id).collect(),
                    None => Vec::new(),
                };
                // The documents that moved with it: those bound to the old name (or below it).
                let moved_docs: Vec<DocId> = match self.wb.as_ref() {
                    Some(wb) => self.docs.iter().filter(|d| wb.docs.get(d.id).and_then(|x| x.path()).is_some_and(|p| p.starts_with(&from))).map(|d| d.id).collect(),
                    None => Vec::new(),
                };
                for d in self.docs.iter_mut() {
                    if at_target.contains(&d.id) && !moved_docs.contains(&d.id) {
                        d.ext_changed = true;
                    }
                    if !moved_docs.contains(&d.id) {
                        continue;
                    }
                    let under: Vec<PathBuf> = d.targets.iter().filter(|t| t.starts_with(&from)).cloned().collect();
                    for t in under {
                        // (A name the user ALSO chose for a Save As that has not run stays.)
                        if !d.save_as.contains(&t) {
                            d.targets.remove(&t);
                        }
                        if let Ok(rel) = t.strip_prefix(&from) {
                            d.targets.insert(if rel.as_os_str().is_empty() { c.path.clone() } else { c.path.join(rel) });
                        }
                    }
                }
                Ok(())
            }
            // A save: the temp file renamed into place, a new file created, or the bytes
            // rewritten in place.
            ChangeKind::Create | ChangeKind::Rename | ChangeKind::Replace | ChangeKind::Rewrite => {
                let Some(i) = who else {
                    if self.skip.c {
                        return Ok(());
                    }
                    return Err(format!("(c) a save wrote {} — no open document is bound to that path (or was asked to be saved there)", c.path.display()));
                };
                if let Some(now) = c.new.clone().or_else(|| self.sim.fs.read_ino(c.ino))
                    && job.is_some_and(|j| j.after_revert.iter().any(|(id, t)| *id == self.docs[i].id && *t == now))
                    && !self.skip.d
                {
                    return Err(format!("(d) the user pressed Revert File and then Save; the save wrote the text they had asked to revert ({:?}) — the Revert was dropped", String::from_utf8_lossy(&now)));
                }
                if job.is_some_and(|j| j.no_land) && !self.skip.e {
                    return Err(format!("(e) a cancelled save (the user was told it did not run) changed {} afterwards", c.path.display()));
                }
                // Another document that may write the same name (two Save As to one name)
                // finds a file there it did not put there: the user's own doing.
                for (j, other) in self.docs.iter_mut().enumerate() {
                    if j != i && other.targets.contains(&c.path) {
                        other.ext_changed = true;
                    }
                }
                let d = &mut self.docs[i];
                if let Some(old) = &c.old
                    && !d.known.contains(old)
                    && !d.allowed.contains(old)
                    && !self.skip.c
                {
                    return Err(format!("(c) a save of {} replaced bytes the user never saw as this document and never chose to overwrite: {:?}", c.path.display(), String::from_utf8_lossy(old)));
                }
                // What the save wrote is the document's own text.
                if let Some(now) = c.new.clone().or_else(|| self.sim.fs.read_ino(c.ino)) {
                    // (d) the Save the user pressed ran: it wrote the text of that press (or later).
                    if d.owed.is_some_and(|o| o.0 != "Revert File") && (d.owed_texts.contains(&now) || d.last_text.as_bytes() == now.as_slice()) {
                        d.owed = None;
                    }
                    d.known.insert(now);
                }
                // A Save As landed: this is the document's path now.
                // The write of a Save As (not of a plain save that happens to write a name the
                // user also chose for a later Save As): the document believes "no file" there
                // until this write is delivered.
                let believes_none = self.wb.as_ref().and_then(|wb| wb.docs.get(d.id)).is_some_and(|x| x.disk.is_none());
                if let Some(k) = d.save_as.iter().position(|t| *t == c.path).filter(|_| believes_none) {
                    d.save_as.remove(k);
                    // (The same name chosen again while this one was still waiting: that
                    // later Save As finds a file where none was when the user chose — it
                    // asks; the user's own doing.)
                    if d.save_as.contains(&c.path) {
                        d.ext_changed = true;
                    }
                    // From now on the document's path is this one (plus the names of Save As /
                    // renames the user asked for that have not happened yet).
                    let pending: Vec<PathBuf> = self.moves.iter().filter(|m| !m.done).map(|m| m.to.clone()).collect();
                    d.targets.retain(|t| *t == c.path || d.save_as.contains(t) || pending.contains(t));
                    d.targets.insert(c.path.clone());
                }
                // (An Overwrite / Replace answer is used up by the save that replaced it.)
                if let Some(old) = &c.old {
                    d.allowed.remove(old);
                }
                let id = d.id;
                self.landed.insert(id);
                Ok(())
            }
        }
    }

    // -------------------------------------------------------------------------- one step

    fn step(&mut self, h: &mut Headless, s: Step) -> Result<(), String> {
        if self.over {
            return Ok(());
        }
        let before_told = self.told();
        let act = self.active();
        let before: Vec<(String, bool)> = {
            let ids: Vec<DocId> = self.docs.iter().map(|d| d.id).collect();
            ids.into_iter().map(|id| (self.text(id), self.wb().docs.get(id).is_some_and(|d| d.is_dirty()))).collect()
        };
        let modal_before = self.wb().modal.as_ref().map(|m| (m.message.clone(), m.background));
        let mut user_edit = false;
        let mut format_edit = false;
        // Quitting (the user decided; a write is landing): the window takes no input — the
        // user's commands (which this test issues directly) cannot be given.
        let s = if self.wb().quitting() && !matches!(s, Step::Type | Step::Answer(_) | Step::Job(..) | Step::Deliver | Step::Watch | Step::Ext(..) | Step::Flush | Step::QuitTimer | Step::Crash | Step::AutoSave | Step::FocusLost | Step::Format(_)) { Step::Deliver } else { s };
        match s {
            Step::Type => {
                self.type_n += 1;
                let c = (b'a' + (self.type_n % 26) as u8) as char;
                self.wb().focus = ferrum::workbench::Focus::Editor;
                self.wb().handle_event(key(c), h.cx());
                user_edit = true;
                // (i) a dialog the user did not ask for must not swallow typing.
                if let (Some(i), Some((msg, true))) = (act, &modal_before)
                    && !self.quitting
                    && !self.skip.i
                    && !asked_for(msg)
                {
                    let id = self.docs[i].id;
                    if self.text(id) == before[i].0 {
                        return Err(format!("(i) the typed character was swallowed by a dialog the user did not ask for: {msg:?}"));
                    }
                }
            }
            Step::Undo | Step::Redo => {
                if self.wb().modal.is_none() {
                    let cmd = if s == Step::Undo { "undo" } else { "redo" };
                    self.wb().run_command(h.cx(), cmd, &Value::Null);
                    user_edit = true;
                }
            }
            Step::Save => {
                if self.wb().modal.is_none() {
                    if let Some(i) = act {
                        if let Some(p) = self.doc_path(self.docs[i].id) {
                            self.read_failed.remove(&p);
                        }
                        self.docs[i].owed = Some(("Save", before_told));
                        // An explicit Save writes the document's path (also of a file that
                        // was deleted: it is created again, the user's choice).
                        let id = self.docs[i].id;
                        let _ = id;
                        for p in self.doc_names(i) {
                            self.docs[i].targets.insert(p);
                            self.docs[i].discarded = false;
                        }
                    }
                    self.wb().run_command(h.cx(), "workbench.action.files.save", &Value::Null);
                }
            }
            Step::SaveAll => {
                if self.wb().modal.is_none() {
                    self.read_failed.clear();
                    self.explicit_save_all();
                    self.wb().run_command(h.cx(), "workbench.action.files.saveAll", &Value::Null);
                }
            }
            Step::AutoSave => self.wb().autosave(h.cx()),
            Step::FocusLost => {
                self.read_failed.clear();
                self.wb().handle_event(Event::Focus(false), h.cx());
                self.wb().handle_event(Event::Focus(true), h.cx());
            }
            Step::Revert => {
                if self.wb().modal.is_none()
                    && let Some(i) = act
                {
                    if let Some(p) = self.doc_path(self.docs[i].id) {
                        self.read_failed.remove(&p);
                    }
                    // The press is for the text the user sees now (also when the document
                    // shows no unsaved changes: a save in flight may make this text "unsaved").
                    self.docs[i].press = Some(before[i].0.clone());
                    if before[i].1 {
                        self.docs[i].owed = Some(("Revert File", before_told));
                        // Saves already being written may still write this text; one asked
                        // for after this press must not (the lane runs the Revert first).
                        // (Only judged when no save was already waiting before this press.)
                        self.sync_jobs();
                        let id = self.docs[i].id;
                        if !self.wb().docs.save_pending(id) {
                            let p = self.doc_path(id);
                            self.docs[i].reverting = Some((before[i].0.clone().into_bytes(), before_told, p));
                        }
                    }
                    self.wb().run_command(h.cx(), "workbench.action.files.revert", &Value::Null);
                }
            }
            Step::Cancel => {
                if self.wb().modal.is_none() {
                    let v0 = self.wb().toasts.version();
                    let landed = self.landed.clone();
                    self.wb().run_command(h.cx(), "workbench.action.files.cancelPendingOperations", &Value::Null);
                    let said: Vec<String> = self.wb().toasts.list.iter().map(|t| t.message.clone()).filter(|m| m.starts_with("Cancelled")).collect();
                    if self.wb().toasts.version() != v0
                        && let Some(msg) = said.last().cloned()
                    {
                        // What the user was told did not run must not land later ...
                        for j in self.jobs.iter_mut().filter(|j| j.name == "ferrum-save") {
                            j.no_land = true;
                        }
                        // ... and must not be on disk already.
                        for i in 0..self.docs.len() {
                            let id = self.docs[i].id;
                            let title = self.wb().docs.get(id).map(|d| d.title()).unwrap_or_default();
                            // (Typed since that save started: "not saved" is true of the newer text.)
                            let text = self.text(id);
                            let all_on_disk = self.doc_path(id).and_then(|p| self.sim.fs.read(&p)).is_some_and(|b| b == text.as_bytes());
                            if landed.contains(&id) && all_on_disk && msg.contains(&format!("{title} was not saved")) && !self.skip.e {
                                return Err(format!("(e) the user was told {msg:?}, but the save of {title} had already put its text on disk"));
                            }
                        }
                    }
                    for d in &mut self.docs {
                        d.owed = None;
                        d.press = None;
                    }
                    // A delete that was still waiting was cancelled (the user was told
                    // "... was not deleted"): the file stays the document's.
                    let new_toast = self.wb().toasts.version() != v0;
                    if let Some(msg) = said.last().filter(|m| new_toast && m.contains("was not deleted")) {
                        // (Named in the message: the deletes that were still waiting; one
                        // that is being performed is not cancelled.)
                        let cancelled = |d: &PathBuf| d.file_name().is_some_and(|n| msg.contains(&format!("'{}' was not deleted", n.to_string_lossy())));
                        let gone: Vec<PathBuf> = self.deletes.iter().filter(|d| cancelled(d)).cloned().collect();
                        self.deletes.retain(|d| !cancelled(d));
                        for i in 0..self.docs.len() {
                            let id = self.docs[i].id;
                            // (Its path now, or the name a rename being performed gave it.)
                            let _ = id;
                            for p in self.doc_names(i) {
                                // (Also a name never written yet — a Save As whose write
                                // the delete had cancelled: it is the document's path.)
                                if gone.iter().any(|g| p.starts_with(g)) && !self.deletes.iter().any(|d| p.starts_with(d)) {
                                    self.docs[i].targets.insert(p);
                                    self.docs[i].discarded = false;
                                }
                            }
                        }
                    }
                }
            }
            Step::Rename(n) => {
                if self.wb().modal.is_none()
                    && let Some(i) = act
                    && let Some(from) = self.doc_user_path(i)
                {
                    let to = self.dir.join(NAMES[n as usize % NAMES.len()]);
                    let id = self.docs[i].id;
                    let on_disk = self.doc_path(id).is_some_and(|p| self.sim.fs.exists(&p));
                    if to != from && on_disk {
                        let ino = self.fs().stat(&from).and_then(|m| m.id).map(|x| x.1);
                        // The user renames what they see: the document's name (also one a
                        // waiting rename will give it).
                        if self.wb().request_move(h.cx(), &HostPath::Local(from.clone()), &HostPath::Local(to.clone()), MoveExec::Script).is_some() {
                            self.moves.push(MoveReq { from, to: to.clone(), ino, told: before_told, done: false });
                            self.docs[i].targets.insert(to);
                        }
                    }
                }
            }
            Step::RenameOther(a, b) => {
                let (from, to) = (self.dir.join(NAMES[a as usize % NAMES.len()]), self.dir.join(NAMES[b as usize % NAMES.len()]));
                // (The explorer lists — and renames — only what is on disk, or the name a
                // waiting rename will give a document.)
                let named = self.sim.fs.exists(&from) || (0..self.docs.len()).any(|i| !self.docs[i].closed && self.doc_user_path(i).as_ref() == Some(&from));
                if self.wb().modal.is_none() && from != to && named {
                    let ino = self.fs().stat(&from).and_then(|m| m.id).map(|x| x.1);
                    // A document the user knows by that name moves with it.
                    // (Also one still bound to that name whose earlier rename is waiting: the
                    // request composes with it — a -> b, then a -> c is a -> c.)
                    let with: Vec<usize> = (0..self.docs.len())
                        .filter(|&i| !self.docs[i].closed && (self.doc_user_path(i).as_ref() == Some(&from) || self.doc_path(self.docs[i].id).as_ref() == Some(&from)))
                        .collect();
                    if self.wb().request_move(h.cx(), &HostPath::Local(from.clone()), &HostPath::Local(to.clone()), MoveExec::Script).is_some() {
                        self.moves.push(MoveReq { from, to: to.clone(), ino, told: before_told, done: false });
                        for i in with {
                            self.docs[i].targets.insert(to.clone());
                        }
                    }
                }
            }
            Step::RenameFolder => {
                if self.wb().modal.is_none() && self.dir != Path::new("/w") && self.fs().exists(&self.dir) {
                    let (from, to) = (self.dir.clone(), PathBuf::from("/w/t"));
                    if from != to && self.wb().request_move(h.cx(), &HostPath::Local(from.clone()), &HostPath::Local(to.clone()), MoveExec::Script).is_some() {
                        self.moves.push(MoveReq { from: from.clone(), to: to.clone(), ino: None, told: before_told, done: false });
                        for d in &mut self.docs {
                            let add: Vec<PathBuf> = d.targets.iter().filter_map(|t| t.strip_prefix(&from).ok().map(|r| to.join(r))).collect();
                            d.targets.extend(add);
                        }
                        self.dir = to;
                    }
                }
            }
            Step::Delete => {
                if self.wb().modal.is_none()
                    && let Some(i) = act
                    && let Some(p) = self.doc_path(self.docs[i].id)
                    // (The explorer lists — and deletes — only what is on disk.)
                    && self.sim.fs.exists(&p)
                {
                    if self.wb().request_delete(h.cx(), &HostPath::Local(p.clone()), MoveExec::Script).is_some() {
                        self.deletes.push(p.clone());
                        self.docs[i].discarded = true;
                        self.docs[i].owed = None;
                        // Saves asked for BEFORE the delete must not bring the file back
                        // (one already past its point of no return completes first).
                        let id = self.docs[i].id;
                        if !self.wb().docs.write_committed(id) {
                            self.docs[i].targets.remove(&p);
                        }
                    }
                }
            }
            Step::DeleteFolder => {
                if self.wb().modal.is_none() && self.dir != Path::new("/w") && self.fs().exists(&self.dir) {
                    let p = self.dir.clone();
                    if self.wb().request_delete(h.cx(), &HostPath::Local(p.clone()), MoveExec::Script).is_some() {
                        self.deletes.push(p.clone());
                        for i in 0..self.docs.len() {
                            let id = self.docs[i].id;
                            let committed = self.wb().docs.write_committed(id);
                            let d = &mut self.docs[i];
                            d.discarded = true;
                            d.owed = None;
                            if !committed {
                                d.targets.retain(|t| !t.starts_with(&p));
                            }
                        }
                    }
                }
            }
            Step::SaveAs(n) => {
                if self.wb().modal.is_none()
                    && let Some(i) = act
                {
                    let to = self.dir.join(NAMES[n as usize % NAMES.len()]);
                    let id = self.docs[i].id;
                    // (... or while a rename through Ferrum is still waiting / being performed:
                    // the name chosen may be taken by the renamed file by then.)
                    if !self.docs[i].save_as.is_empty() || !self.wb().moves.is_empty() {
                        self.docs[i].h_exempt = true;
                    }
                    // (Save As onto the document's own name is a plain explicit Save: it
                    // writes the document's path — the name a rename asked for gives it.)
                    if self.doc_path(id).as_ref() == Some(&to) {
                        for p in self.doc_names(i) {
                            self.docs[i].targets.insert(p);
                        }
                        self.docs[i].discarded = false;
                    }
                    self.docs[i].targets.insert(to.clone());
                    self.docs[i].save_as.push(to.clone());
                    // (A file already there differs from the document: the user's own doing.)
                    if self.sim.fs.exists(&to) {
                        self.docs[i].ext_changed = true;
                    }
                    self.docs[i].owed = Some(("Save As", before_told));
                    self.wb().save_as_to(h.cx(), id, to);
                }
            }
            Step::Close => {
                if self.wb().modal.is_none() {
                    self.wb().run_command(h.cx(), "workbench.action.closeActiveEditor", &Value::Null);
                }
            }
            Step::Quit => {
                if self.wb().modal.is_none() {
                    self.wb().handle_event(Event::CloseRequested, h.cx());
                }
            }
            Step::Answer(b) => {
                if let Some((msg, buttons, doc)) = self.wb().modal.as_ref().map(|m| (m.message.clone(), m.buttons.clone(), m.doc)) {
                    let b = b as usize % buttons.len();
                    let label = buttons[b].as_str();
                    let target = doc.and_then(|id| self.docs.iter().position(|d| d.id == id));
                    match label {
                        // The user chooses to replace what is there NOW (what they were told about).
                        "Overwrite" | "Replace" | "Save Anyway" => {
                            if let Some(i) = target {
                                let now: Vec<Vec<u8>> = self.docs[i].targets.iter().filter_map(|t| self.sim.fs.read(t)).collect();
                                self.docs[i].allowed.extend(now);
                                self.docs[i].owed = Some(("Save", before_told));
                                // (The file being replaced differs from the document: the
                                // user's own doing, not a false alarm.)
                                self.docs[i].ext_changed = true;
                            }
                            // (Replace of a Save As: the editor open at the target is discarded.)
                            if label == "Replace" {
                                for d in &mut self.docs {
                                    if Some(d.id) != doc {
                                        d.dont_save = true;
                                        d.discarded = true;
                                    }
                                }
                            }
                        }
                        "Reload" => {
                            if let Some(i) = target {
                                let id = self.docs[i].id;
                                self.docs[i].press = Some(self.text(id));
                            }
                        }
                        "Don't Save" | "Quit Anyway" | "Quit and Keep Changes" => {
                            let all = msg.contains("file(s)") || msg.contains("files?") || msg.contains("file?") || label != "Don't Save";
                            for d in &mut self.docs {
                                if all || Some(d.id) == doc {
                                    d.dont_save = true;
                                    d.discarded = true;
                                    d.owed = None;
                                }
                            }
                            if msg.contains("file(s)") || label != "Don't Save" {
                                self.quitting = true;
                            }
                        }
                        "Save" | "Save All" | "Save Them Too" => {
                            self.explicit_save_all();
                            if msg.contains("file(s)") {
                                self.quitting = true;
                            }
                        }
                        "Cancel" | "Keep My Changes" | "Skip Them" => {
                            if let Some(i) = target {
                                self.docs[i].owed = None;
                            }
                            self.quitting = false;
                        }
                        _ => {}
                    }
                    self.wb().answer_modal(h.cx(), b);
                }
            }
            Step::Job(k, plan) => {
                self.sync_jobs();
                if !self.jobs.is_empty() {
                    let k = k as usize % self.jobs.len();
                    if self.run_job(h, k, plan) {
                        return self.crash(h);
                    }
                }
            }
            Step::Deliver => {
                self.wb().on_wake(h.cx());
                self.read_failed.extend(self.read_failed_new.drain());
                self.landed.clear();
            }
            Step::Watch => {
                if let Some(e) = self.watch.pop_front() {
                    // (A re-read in flight is followed by the one this event asks for.)
                    self.read_failed.remove(&e.path);
                    self.read_failed_new.remove(&e.path);
                    self.wb().doc_fs_events(&[e]);
                    self.wb().on_wake(h.cx());
                    self.read_failed.extend(self.read_failed_new.drain());
                    self.landed.clear();
                }
            }
            Step::Ext(n, kind) => {
                // A name of the folder, or (n >= 6) the open document's own file.
                let own = self.docs.iter().find(|d| !d.closed).map(|d| d.id).and_then(|id| self.doc_path(id));
                let p = match own {
                    Some(p) if n as usize >= NAMES.len() => p,
                    _ => self.dir.join(NAMES[n as usize % NAMES.len()]),
                };
                self.ext(&p, kind);
            }
            Step::Hold => self.wb().test_hold_saves = true,
            Step::Format(k) => {
                let waiting: Vec<DocId> = self.wb().save_requests.keys().copied().collect();
                if let Some(&id) = waiting.iter().min() {
                    if k % 3 == 1 {
                        // The formatter's edits arrive (through the edit path, as its own).
                        let len = self.wb().docs.get(id).map_or(0, |d| d.buffer.len_bytes());
                        let _ = self.wb().apply_edits(id, &[(len..len, " ".to_string())], ferrum::docs::bus::EditOrigin::SaveHook, None, ferrum::workbench::UndoGroup::Separate);
                        format_edit = true;
                    }
                    self.wb().resume_save(h.cx(), id);
                    self.wb().on_wake(h.cx());
                    self.read_failed.extend(self.read_failed_new.drain());
                    self.landed.clear();
                }
            }
            Step::Switch => {
                let ids: Vec<DocId> = self.docs.iter().filter(|d| !d.closed).map(|d| d.id).collect();
                let cur = self.wb().active_doc_id();
                if let Some(&other) = ids.iter().find(|id| Some(**id) != cur) {
                    self.wb().open_doc(h.cx(), other, OpenOptions::default());
                }
            }
            Step::Flush => {
                let wb = self.wb();
                wb.journal.flush(&mut wb.docs, true);
                for i in 0..self.docs.len() {
                    let id = self.docs[i].id;
                    let dirty = self.wb().docs.get(id).is_some_and(|d| d.is_dirty());
                    let t = self.text(id);
                    self.docs[i].hist = dirty.then(|| vec![t]);
                }
            }
            Step::QuitTimer => self.wb().handle_event(Event::Timer(ferrum::workbench::TIMER_QUIT_WAIT), h.cx()),
            Step::Crash => return self.crash(h),
        }
        self.after(h, &before, user_edit, format_edit, before_told)
    }

    /// The user asked for every document to be saved (Save All, the Save button of a close /
    /// quit prompt): each may write its path — also one whose file was deleted.
    fn explicit_save_all(&mut self) {
        for i in 0..self.docs.len() {
            let id = self.docs[i].id;
            if !self.docs[i].closed {
                // (Its path now, and the name a rename being performed gives it.)
                let _ = id;
                for p in self.doc_names(i) {
                    self.docs[i].targets.insert(p);
                    self.docs[i].discarded = false;
                }
            }
        }
    }

    /// Every name document `i` has on the way of the renames the user asked for (its path
    /// now first): one of them FAILING leaves the document at the name before it.
    fn doc_names(&mut self, i: usize) -> Vec<PathBuf> {
        let id = self.docs[i].id;
        let Some(mut p) = self.doc_path(id) else { return Vec::new() };
        let mut out = vec![p.clone()];
        for m in &self.moves {
            if let Ok(rel) = p.strip_prefix(&m.from) {
                p = if rel.as_os_str().is_empty() { m.to.clone() } else { m.to.join(rel) };
                out.push(p.clone());
            }
        }
        out
    }

    /// The path the USER knows document `i` by (after the renames they asked for).
    fn doc_user_path(&mut self, i: usize) -> Option<PathBuf> {
        let id = self.docs[i].id;
        let mut p = self.doc_path(id)?;
        for m in &self.moves {
            if let Ok(rel) = p.strip_prefix(&m.from) {
                p = if rel.as_os_str().is_empty() { m.to.clone() } else { m.to.join(rel) };
            }
        }
        Some(p)
    }

    /// Bookkeeping and per-step invariants after a step.
    fn after(&mut self, h: &mut Headless, before: &[(String, bool)], user_edit: bool, format_edit: bool, before_told: u64) -> Result<(), String> {
        let _ = h;
        let wb = self.wb();
        wb.journal.sync(Duration::from_secs(10));
        self.note_modal();
        // A pending Revert is over when the user was told something (refused / failed),
        // edited again, or the text changed (it landed) — before the jobs this step
        // started are looked at (a save that follows a FAILED revert may write the text).
        let told_now = self.told();
        for i in 0..self.docs.len() {
            // (Landed with the pressed text: no Revert left on the lane and the file it was
            // pressed for holds exactly that text — what it read.)
            let id = self.docs[i].id;
            let landed_same = self.docs[i].reverting.as_ref().is_some_and(|r| {
                let on_lane = self.wb.as_ref().and_then(|wb| wb.docs.lane(id)).is_some_and(|l| l.head.as_ref().is_some_and(|h| matches!(h.req, ferrum::docs::lane::Req::Revert { .. })) || l.queue.iter().any(|(_, q)| matches!(q, ferrum::docs::lane::Req::Revert { .. })));
                !on_lane && r.2.as_ref().and_then(|p| self.sim.fs.read(p)).is_some_and(|b| b == r.0)
            });
            if landed_same || self.docs[i].reverting.as_ref().is_some_and(|r| told_now > r.1 || user_edit || self.wb.as_ref().and_then(|wb| wb.docs.get(self.docs[i].id)).is_none_or(|d| !d.is_dirty() || d.buffer.text().as_bytes() != r.0.as_slice())) {
                self.docs[i].reverting = None;
            }
        }
        self.sync_jobs();
        self.drain_log(None)?;
        if let Some(e) = self.pending_error.take() {
            return Err(e);
        }
        // A delete through Ferrum that FAILED (the user was told): the file stays the
        // document's, as if it had not been asked for.
        let failed_paths: Vec<PathBuf> = self.wb().toasts.list.iter().filter_map(|t| t.message.strip_prefix("Delete failed for ")).filter_map(|m| m.split_once(": ")).map(|x| PathBuf::from(x.0)).collect();
        if failed_paths.len() > self.delete_failures {
            self.deletes.retain(|d| !failed_paths.contains(d));
            for i in 0..self.docs.len() {
                let id = self.docs[i].id;
                if let Some(p) = self.doc_path(id).filter(|p| self.sim.fs.exists(p) && !self.deletes.iter().any(|d| p.starts_with(d))) {
                    self.docs[i].targets.insert(p);
                    self.docs[i].discarded = false;
                }
            }
        }
        self.delete_failures = failed_paths.len();
        self.audit_removals(before)?;
        if self.wb().quit_requested {
            return self.quit_done(h);
        }
        let told = self.told();
        for i in 0..self.docs.len() {
            if self.docs[i].closed {
                continue;
            }
            let id = self.docs[i].id;
            let Some((dirty, conflict)) = self.wb().docs.get(id).map(|d| (d.is_dirty(), d.conflict)) else {
                // Closed: with unsaved changes only by the user's choice (or saved).
                self.docs[i].closed = true;
                // (Saved: a save of this document wrote exactly that text.)
                // (... or the user pressed Revert File for exactly that text.)
                let saved = self.docs[i].known.contains(before[i].0.as_bytes()) || self.docs[i].press.as_deref() == Some(before[i].0.as_str());
                if before[i].1 && !self.docs[i].discarded && !self.docs[i].dont_save && !saved && !self.skip.b {
                    return Err(format!("(b) the editor of document {id} was closed with unsaved changes the user never chose to discard"));
                }
                continue;
            };
            let text = self.text(id);
            let (old, was_dirty) = (&before[i].0, before[i].1);
            if text != *old {
                let participants = self.final_newline && text == format!("{old}\n");
                let pressed = self.docs[i].press.as_deref() == Some(old.as_str());
                if !(user_edit || format_edit || participants || pressed || !was_dirty || self.skip.b) {
                    return Err(format!("(b) the text of document {id} was replaced ({old:?} -> {text:?}) although it had unsaved changes and the user did not ask to revert / reload exactly that text"));
                }
                self.docs[i].press = None;
                if let Some(hist) = self.docs[i].hist.as_mut() {
                    hist.push(text.clone());
                }
                if self.docs[i].owed.is_some() {
                    self.docs[i].owed_texts.push(text.clone().into_bytes());
                }
                if !(user_edit || format_edit || participants) {
                    // A reload / revert landed: the destructive choice (or nothing to lose).
                    self.docs[i].hist = None;
                    if self.docs[i].owed.is_some_and(|o| o.0 == "Revert File") {
                        self.docs[i].owed = None;
                    }
                }
            }
            if !dirty {
                // Shown clean: this text is what the user knows as the file's.
                if !conflict {
                    self.docs[i].known.insert(text.clone().into_bytes());
                }
                self.docs[i].hist = None;
                self.docs[i].owed = None;
            }
            // (h) "changed on disk" only when another program changed the file.
            if conflict && !self.docs[i].ext_changed && !self.docs[i].h_exempt && !self.skip.h {
                return Err(format!("(h) document {id} is flagged 'changed on disk' although no other program changed its file"));
            }
            if !dirty && !conflict && self.docs[i].save_as.is_empty() {
                let p = self.doc_path(id);
                if p.as_ref().and_then(|p| self.sim.fs.read(p)).is_some_and(|b| b == text.as_bytes()) {
                    self.docs[i].ext_changed = false;
                }
            }
            if self.docs[i].owed.is_some_and(|o| told > o.1) {
                self.docs[i].owed = None;
            }
            if self.docs[i].owed.is_none() {
                self.docs[i].owed_texts.clear();
            } else if self.docs[i].owed_texts.is_empty() {
                self.docs[i].owed_texts.push(text.clone().into_bytes());
            }
            self.docs[i].last_text = text;
            self.docs[i].last_path = self.doc_path(id);
            self.docs[i].was_dirty = dirty;
        }
        let _ = before_told;
        Ok(())
    }

    /// The invariant, from the proofs the production code recorded: recovery data of a
    /// document went only because its text is on disk (a save of the document wrote exactly
    /// this text, or it is the text loaded / shown clean), or because the user pressed a
    /// button that discards it.
    fn audit_removals(&mut self, before: &[(String, bool)]) -> Result<(), String> {
        for i in 0..self.docs.len() {
            let id = self.docs[i].id;
            let now = self.doc_path(id);
            let d = &self.docs[i];
            let keys: Vec<String> = d.targets.iter().chain(d.last_path.iter()).chain(d.save_as.iter()).chain(now.iter()).map(|p| ferrum::journal::dir_key_for_path(p)).collect();
            for k in keys {
                self.dir_docs.entry(k).or_default().insert(id);
            }
        }
        let removed: Vec<(String, PathBuf)> = match self.wb().journal.stats.removals.lock().unwrap().as_mut() {
            Some(v) => std::mem::take(v),
            None => Vec::new(),
        };
        if removed.is_empty() || self.skip.g {
            return Ok(());
        }
        for (label, file) in removed {
            if self.verbose {
                eprintln!("    recovery data removed on '{label}': {}", file.display());
            }
            let Some(dir) = file.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()) else { continue };
            // (Journals are kept per path: when two documents have had to do with one path —
            // a Save As onto another document's name, a rename — the journal cannot be
            // attributed from outside; those removals are judged by (g) and (q) only.)
            if self.dir_docs.get(&dir).is_some_and(|d| d.len() > 1) {
                continue;
            }
            for i in 0..self.docs.len() {
                let id = self.docs[i].id;
                // Whose journal: the document bound to that path (now, or before the step).
                let mut paths: Vec<PathBuf> = Vec::new();
                paths.extend(self.docs[i].last_path.clone());
                paths.extend(self.doc_path(id));
                if !paths.iter().any(|p| ferrum::journal::dir_key_for_path(p) == dir) {
                    continue;
                }
                let d = &self.docs[i];
                let text_now = self.wb.as_ref().and_then(|wb| wb.docs.get(id)).map(|x| x.buffer.text());
                let on_disk = |t: &str| d.known.contains(t.as_bytes());
                let ok = if label == "saved" || label.starts_with("nothing:CleanDocument") {
                    // "The work is on disk": checked independently of the application.
                    text_now.as_deref().is_none_or(on_disk) || on_disk(&before[i].0) || d.closed
                } else if label.starts_with("user:") {
                    d.discarded || d.dont_save || d.press.is_some() || label.contains("Keep") || !before[i].1
                } else {
                    true
                };
                if !ok {
                    return Err(format!("(I1) recovery data of document {id} was removed on the proof '{label}', but that proof does not hold: text {:?} (before the step {:?}, unsaved {}), known on disk {:?}, discarded {}, press {:?}", text_now, before[i].0, before[i].1, d.known.iter().map(|k| String::from_utf8_lossy(k).into_owned()).collect::<Vec<_>>(), d.discarded, d.press));
                }
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------------------- rest

    /// Let everything finish: formatters answer, dialogs are answered with their safe
    /// button, watcher events and completions are delivered, jobs run.
    fn settle(&mut self, h: &mut Headless) -> Result<(), String> {
        for _ in 0..200 {
            if self.over {
                return Ok(());
            }
            self.sync_jobs();
            let held: Vec<DocId> = self.wb().save_requests.keys().copied().collect();
            let step = if self.wb().modal.is_some() {
                let b = self.wb().modal.as_ref().map_or(0, |m| m.cancel);
                Step::Answer(b as u8)
            } else if !held.is_empty() {
                self.wb().test_hold_saves = false;
                Step::Format(0)
            } else if !self.jobs.is_empty() {
                Step::Job(0, Plan::default())
            } else if !self.watch.is_empty() {
                Step::Watch
            } else if self.wb().docs.any_lane() || !self.wb().moves.is_empty() || !self.landed.is_empty() {
                Step::Deliver
            } else {
                // One more wake: nothing may be left to do.
                self.step(h, Step::Deliver)?;
                self.sync_jobs();
                if self.jobs.is_empty() && self.watch.is_empty() && self.wb.as_ref().is_some_and(|w| w.modal.is_none()) {
                    return Ok(());
                }
                continue;
            };
            if self.verbose {
                eprintln!("  (settling) {}", words(&step));
            }
            self.step(h, step)?;
        }
        Err("(f) the application never came to rest (200 settling steps)".into())
    }

    /// Invariants at rest.
    fn check_rest(&mut self) -> Result<(), String> {
        if self.over {
            return Ok(());
        }
        let skip = self.skip;
        // (d) every rename the user asked for through Ferrum was performed, or the user was
        // told something since (it failed, was refused, was cancelled).
        let told = self.told();
        // (Renamed back before it started — a -> b, then b -> a — is done by doing nothing.)
        let back = |k: usize| {
            let mut cur = self.moves[k].to.clone();
            for m in &self.moves[k + 1..] {
                if m.from == cur {
                    cur = m.to.clone();
                }
            }
            cur == self.moves[k].from
        };
        // (A later request about the same file — its old name, or the name an earlier request
        // gave it — replaces / continues the earlier one: the LAST request of a chain is the
        // one that must have happened.)
        // (All requests about one file — connected through its names — are one obligation.)
        let comp: Vec<usize> = {
            let mut names: Vec<(PathBuf, usize)> = Vec::new();
            let mut c: Vec<usize> = Vec::new();
            for (k, m) in self.moves.iter().enumerate() {
                let hit: Vec<usize> = names.iter().filter(|(n, _)| *n == m.from || *n == m.to).map(|x| x.1).collect();
                let id = hit.iter().copied().min().unwrap_or(k);
                for (_, g) in names.iter_mut() {
                    if hit.contains(g) {
                        *g = id;
                    }
                }
                for x in c.iter_mut() {
                    if hit.contains(x) {
                        *x = id;
                    }
                }
                names.push((m.from.clone(), id));
                names.push((m.to.clone(), id));
                c.push(id);
            }
            c
        };
        let superseded = |k: usize| (k + 1..self.moves.len()).any(|j| comp[j] == comp[k]);
        let undone = (0..self.moves.len()).find(|&k| !self.moves[k].done && told <= self.moves[k].told && !back(k) && !superseded(k) && !(0..k).any(|j| !self.moves[j].done && back(j)));
        if let Some(m) = undone.map(|k| &self.moves[k])
            && !skip.d
        {
            return Err(format!("(d) the user renamed {} to {} through Ferrum; it was neither done nor was the user told anything", m.from.display(), m.to.display()));
        }
        if !skip.f {
            if self.wb().docs.any_lane() {
                return Err(format!("(f) a lane is left at rest: {:?}", self.wb().docs.lane_docs()));
            }
            if !self.wb().moves.is_empty() {
                return Err("(f) a move is left in the move book at rest".into());
            }
            let may_stay = self.temp_may_stay.load(Ordering::Relaxed);
            if let Some(n) = self.fs().names().into_iter().find(|n| (is_temp(n) && !may_stay) || n.to_string_lossy().contains(".ferrum-kept")) {
                return Err(format!("(f) a file was left behind: {}", n.display()));
            }
        }
        for i in 0..self.docs.len() {
            if self.docs[i].closed {
                continue;
            }
            let id = self.docs[i].id;
            let Some(d) = self.wb().docs.get(id) else { continue };
            let (dirty, conflict, deleted, believed, path, title) = (d.is_dirty(), d.conflict, d.deleted_on_disk, d.disk, d.path().map(Path::to_path_buf), d.title());
            let text = d.buffer.text();
            let Some(path) = path else { continue };
            let on_disk = self.fs().read(&path);
            let real = self.fs().stat(&path).map(|m| ferrum::docs::DiskStamp { mtime: m.mtime, len: m.len, id: m.id });
            if !skip.a {
                // The re-read of THIS file failed and no relevant event came since: the application cannot know the file's state; the re-read is owed
                // (retried at the next watcher event, focus, save or revert) — whatever the
                // document shows meanwhile ("deleted", "changed on disk", its old text).
                // `LANE_MODEL_STRICT_READ`: only while the document SHOWS it (its tab says "could not re-read" from the first failure on).
                let strict = std::env::var_os("LANE_MODEL_STRICT_READ").is_some();
                let owed = self.read_failed.contains(&path) || self.read_failed_new.contains(&path);
                let shown = ferrum::tabs::tab_title(&self.wb().docs, id).ends_with("(could not re-read)");
                if owed && self.wb().docs.reread_failure(id).is_some() && (!strict || shown) {
                    continue;
                }
                if deleted != on_disk.is_none() && (deleted || believed.is_some()) {
                    return Err(format!("(a) '{title}': marked deleted = {deleted}, but its file {} at rest", if on_disk.is_some() { "exists" } else { "does not exist" }));
                }
                // (... or the application quit before the re-read of an external change ran:
                // nothing is shown any more, nothing was written.)
                let quit = self.wb.as_ref().is_some_and(|wb| wb.quit_requested);
                let read_failed = (self.read_failed.contains(&path) || self.read_failed_new.contains(&path)) && std::env::var_os("LANE_MODEL_STRICT_READ").is_none();
                if !deleted && !conflict && (read_failed || quit) && believed != real {
                    continue; // (an unobserved change after a failed re-read: the next save asks)
                }
                if !dirty && !deleted {
                    if on_disk.as_deref() != Some(text.as_bytes()) {
                        return Err(format!("(a) '{title}' is shown without unsaved changes, but its file holds {:?} and the editor {:?}", on_disk.map(|b| String::from_utf8_lossy(&b).into_owned()), text));
                    }
                    if believed != real {
                        return Err(format!("(a) '{title}' is clean, but the stamp it believes ({believed:?}) is not its file's ({real:?})"));
                    }
                    if conflict {
                        return Err(format!("(a) '{title}' has no unsaved changes but is still flagged 'changed on disk' at rest"));
                    }
                }
            }
            if !skip.believed && !deleted && on_disk.is_some() && conflict != (believed != real) {
                return Err(format!("(a) '{title}': 'changed on disk' is {conflict}, but the believed stamp {} the file's real stamp (believed {believed:?}, real {real:?})", if believed == real { "is" } else { "is not" }));
            }
            let _ = &title;
            if let Some((what, _)) = self.docs[i].owed
                && dirty
                && !skip.d
            {
                return Err(format!("(d) the user pressed {what} for '{title}'; it neither ran nor was the user told anything"));
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------------------- crash, quit

    /// The process is killed: whatever was durable in the journal must be offered again
    /// when the files are opened by the next process (g).
    fn crash(&mut self, h: &mut Headless) -> Result<(), String> {
        let mut expect: Vec<(PathBuf, Vec<PathBuf>, Vec<String>)> = Vec::new();
        for i in 0..self.docs.len() {
            let id = self.docs[i].id;
            if self.docs[i].closed || self.docs[i].discarded {
                continue;
            }
            let Some(p) = self.doc_path(id) else { continue };
            let dirty = self.wb().docs.get(id).is_some_and(|d| d.is_dirty());
            if let (true, Some(hist)) = (dirty, self.docs[i].hist.clone()) {
                // (The names the document had before — Save As, renames: until the journal's
                // next flush after a rebind the work is recovered under the previous name.)
                let mut names = vec![p.clone()];
                for n in self.docs[i].save_as.iter().chain(self.docs[i].last_path.iter()).chain(self.docs[i].targets.iter()) {
                    if !names.contains(n) {
                        names.push(n.clone());
                    }
                }
                expect.push((p, names, hist));
            }
        }
        self.wb = None; // (the journal's writer stops; nothing is cleaned up)
        self.sim.drop_jobs();
        self.sim.fs.set_hook(None);
        self.sim.fs.revive();
        self.sim.fs.take_log();
        self.jobs.clear();
        self.over = true;
        if self.skip.g {
            return Ok(());
        }
        let mut wb = new_workbench(h, &self.sim, &self.jroot);
        for (p, names, hist) in expect {
            let mut offered = Vec::new();
            for n in &names {
                wb.open_file(h.cx(), n, OpenOptions::default());
                for _ in 0..50 {
                    match self.sim.take(0) {
                        Some((_, job)) => job(),
                        None => break,
                    }
                    wb.on_wake(h.cx());
                }
                wb.on_wake(h.cx());
                // (Restored into the editor: the document is shown with unsaved changes.)
                if let Some(d) = wb.docs.by_path(n).and_then(|id| wb.docs.get(id)).filter(|d| *n == p || d.is_dirty()) {
                    offered.push(d.buffer.text());
                }
                if offered.iter().any(|o| hist.contains(o)) {
                    break;
                }
            }
            // Recovered copies offered in notifications.
            let tokens: Vec<u64> = wb.toasts.list.iter().flat_map(|t| t.actions.iter()).filter_map(|a| a.args.get("token").and_then(Value::as_u64)).collect();
            for t in tokens {
                if let Some(ferrum::journal::Action::Copy { text, .. }) = wb.journal.take_action(t) {
                    offered.push(text);
                }
            }
            // The file cannot be reached (its folder is gone): the journal is left as it is
            // and offered as a copy ("Open Recovered Copy" of the leftover) — the work is
            // still there.
            let leftover_offered = wb.toasts.list.iter().flat_map(|t| t.actions.iter()).any(|a| a.label == "Open Recovered Copy") && std::fs::read_dir(&self.jroot).into_iter().flatten().flatten().any(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten().any(|f| f.path().extension().is_some_and(|x| x == "fjl")));
            if !offered.iter().any(|o| hist.contains(o)) && !leftover_offered {
                if self.verbose {
                    for d in std::fs::read_dir(&self.jroot).into_iter().flatten().flatten() {
                        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                            eprintln!("    journal file {} ({} bytes)", f.path().display(), f.metadata().map(|m| m.len()).unwrap_or(0));
                        }
                    }
                    for t in &wb.toasts.list {
                        eprintln!("    toast: {}", t.message);
                    }
                    let d = wb.docs.by_path(&p).and_then(|id| wb.docs.get(id));
                    eprintln!("    doc there: {:?}", d.map(|d| (d.is_ready(), d.is_dirty(), d.deleted_on_disk)));
                }
                return Err(format!("(g) after the kill, the unsaved text of {} is not offered again: durable in the journal were {hist:?}; restored / offered: {offered:?}", p.display()));
            }
        }
        Ok(())
    }

    /// The application quit: nothing the user decided about is offered again (q), and what
    /// was to be saved is saved (a).
    fn quit_done(&mut self, h: &mut Headless) -> Result<(), String> {
        let mut paths = Vec::new();
        for i in 0..self.docs.len() {
            let id = self.docs[i].id;
            if self.docs[i].closed {
                continue;
            }
            let Some(d) = self.wb().docs.get(id) else { continue };
            let (dirty, deleted, text, title) = (d.is_dirty(), d.deleted_on_disk, d.buffer.text(), d.title());
            let Some(p) = d.path().map(Path::to_path_buf) else { continue };
            if dirty && !self.docs[i].discarded && !self.docs[i].dont_save && !self.skip.q {
                return Err(format!("(q) the application quit with unsaved changes in '{title}' the user never chose to discard"));
            }
            // (Any name on the way of the renames the user asked for.)
            let mut names = vec![p.clone()];
            let mut cur = p.clone();
            for m in &self.moves {
                if let Ok(rel) = cur.strip_prefix(&m.from) {
                    cur = if rel.as_os_str().is_empty() { m.to.clone() } else { m.to.join(rel) };
                    names.push(cur.clone());
                }
            }
            // (A file the user deleted through Ferrum a moment ago is gone by their choice —
            // also under the name a rename of theirs had just given it, not yet delivered).
            let deleted_by_user = names.iter().any(|n| self.deletes.iter().any(|d| n.starts_with(d)));
            // (... and one whose rename through Ferrum was done on disk but not yet
            // delivered when the user quit is at its new name.)
            let at_new_name = names.iter().any(|n| self.sim.fs.read(n).as_deref() == Some(text.as_bytes()));
            // (Not a document the user answered Don't Save / Quit Anyway about: a save still
            // being delivered then — the text it wrote may not be the text shown.)
            if !dirty && !deleted && !deleted_by_user && !at_new_name && !self.docs[i].dont_save && !self.skip.a && self.sim.fs.read(&p).as_deref() != Some(text.as_bytes()) && !self.docs[i].ext_changed {
                return Err(format!("(a) at quit '{title}' was shown saved, but its file does not hold its text"));
            }
            paths.push(p);
        }
        let keep = self.wb().keep_journals_at_exit;
        if self.verbose {
            let mut files = Vec::new();
            for d in std::fs::read_dir(&self.jroot).into_iter().flatten().flatten() {
                files.push(d.path());
                files.extend(std::fs::read_dir(d.path()).into_iter().flatten().flatten().map(|f| f.path()));
            }
            eprintln!("    journal files at quit: {files:?}");
        }
        self.wb = None;
        self.sim.drop_jobs();
        self.sim.fs.take_log();
        self.jobs.clear();
        self.over = true;
        if self.skip.q || keep {
            return Ok(());
        }
        let mut wb = new_workbench(h, &self.sim, &self.jroot);
        for p in paths {
            if !self.sim.fs.exists(&p) {
                continue;
            }
            wb.open_file(h.cx(), &p, OpenOptions::default());
            for _ in 0..50 {
                match self.sim.take(0) {
                    Some((_, job)) => job(),
                    None => break,
                }
                wb.on_wake(h.cx());
            }
            wb.on_wake(h.cx());
            let Some(d) = wb.docs.by_path(&p).and_then(|id| wb.docs.get(id)) else { continue };
            if d.is_dirty() || wb.toasts.list.iter().any(|t| t.key.as_deref().is_some_and(|k| k.starts_with("journal."))) {
                return Err(format!("(q) after a quit the user decided, {} is offered again at the next start (restored: {}, notifications: {:?})", p.display(), d.is_dirty(), wb.toasts.list.iter().map(|t| t.message.clone()).collect::<Vec<_>>()));
            }
        }
        Ok(())
    }
}

/// Dialogs that are the consequence of the user's own action (a Save / Save As / close /
/// quit they asked for, answered when the operation got there): they may take the keyboard.
fn asked_for(message: &str) -> bool {
    ["since you opened it", "Failed to save", "was opened with invalid characters", "Still saving", "Do you want to save", "already exists", "is open with unsaved changes", "Also save"].iter().any(|m| message.contains(m))
}

/// Another program acts on `p` (`n`: a counter making its texts unique).
fn ext_act(fs: &MemFs, p: &Path, kind: u8, n: &mut u32) {
    *n += 1;
    let text = format!("ext {n}\n");
    match kind % 8 {
        0 | 7 => {
            fs.ext_write(p, text.as_bytes());
        }
        1 => {
            fs.ext_replace(p, text.as_bytes());
        }
        2 => {
            let away = p.with_file_name(format!("moved-away-{n}"));
            if fs.ext_rename(p, &away) {
                fs.ext_write(p, text.as_bytes());
            }
        }
        3 => {
            fs.ext_remove(p);
        }
        4 => {
            let away = p.with_file_name(format!("moved-away-{n}"));
            fs.ext_rename(p, &away);
        }
        5 => fs.ext_set_readonly(p, true),
        _ => fs.ext_set_readonly(p, false),
    }
}

// ------------------------------------------------------------------------------ running

fn run_case(h: &mut Headless, state: &Path, seed: u64, steps: &[Step], skip: Skip, verbose: bool) -> Result<(), String> {
    let mut w = World::new(h, seed, state, skip, verbose);
    let r = (|| {
        for s in steps {
            if verbose {
                eprintln!("- {}", words(s));
            }
            w.step(h, *s)?;
            if verbose && !w.over {
                for d in &w.docs {
                    let id = d.id;
                    if let Some(x) = w.wb.as_ref().and_then(|wb| wb.docs.get(id)) {
                        eprintln!("    doc {id} {:?}: {:?} dirty {} conflict {} deleted {} | disk {:?} | modal {:?} | ext_changed {} targets {:?}", x.path(), x.buffer.text(), x.is_dirty(), x.conflict, x.deleted_on_disk, x.path().and_then(|p| w.sim.fs.read(p)).map(|b| String::from_utf8_lossy(&b).into_owned()), w.wb.as_ref().and_then(|wb| wb.modal.as_ref()).map(|m| m.message.clone()), d.ext_changed, d.targets);
                    }
                }
            }
        }
        w.settle(h)?;
        w.check_rest()
    })();
    // The case's journal folder goes with it.
    drop(w.wb.take());
    let _ = std::fs::remove_dir_all(&w.jroot);
    r
}

fn case_steps(seed: u64) -> Vec<Step> {
    gen_steps(&mut Rng(seed))
}

/// Remove steps while the case still fails (in any way).
fn shrink(h: &mut Headless, state: &Path, seed: u64, mut steps: Vec<Step>, skip: Skip) -> (Vec<Step>, String) {
    let mut err = run_case(h, state, seed, &steps, skip, false).err().unwrap_or_default();
    let mut i = 0;
    while i < steps.len() {
        let mut t = steps.clone();
        t.remove(i);
        match run_case(h, state, seed, &t, skip, false) {
            Err(e) => {
                steps = t;
                err = e;
            }
            Ok(()) => i += 1,
        }
    }
    (steps, err)
}

fn report(seed: u64, steps: &[Step], err: &str) -> String {
    let mut s = format!("\ncase seed {seed} (LANE_MODEL_ONE={seed}): {err}\nsteps:\n");
    for (i, st) in steps.iter().enumerate() {
        s.push_str(&format!("  {}. {}\n", i + 1, words(st)));
    }
    s
}

/// The private folder of this test process (settings, state, the cases' journals): set
/// once, BOTH the config and the state folder (never the user's real ones).
fn state_dir() -> &'static Path {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let base = if Path::new("/dev/shm").is_dir() { PathBuf::from("/dev/shm") } else { std::env::temp_dir() };
        let t = tempfile::Builder::new().prefix("fm").tempdir_in(base).unwrap();
        // SAFETY: inside the once-initializer, before any workbench of this process exists.
        unsafe {
            std::env::set_var("FERRUM_CONFIG_DIR", t.path().join("c"));
            std::env::set_var("FERRUM_STATE_DIR", t.path().join("s"));
        }
        t
    })
    .path()
}

fn env_u64(k: &str, d: u64) -> u64 {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

/// Run `cases` cases from `seed` on `threads` threads; the first failure (lowest case
/// index) is shrunk and returned.
fn run_many(state: &Path, seed: u64, cases: u64, threads: u64, skip: Skip) -> Option<String> {
    let next = AtomicU64::new(0);
    let failed: Mutex<Option<(u64, u64)>> = Mutex::new(None);
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                let mut h = Headless::new(TextConfig::default()).expect("offscreen renderer");
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= cases || failed.lock().unwrap().is_some_and(|f| f.0 < i) {
                        break;
                    }
                    let cs = Rng(seed ^ i.wrapping_mul(0x2545_f491_4f6c_dd1d)).next();
                    if run_case(&mut h, state, cs, &case_steps(cs), skip, false).is_err() {
                        let mut f = failed.lock().unwrap();
                        if f.is_none_or(|x| i < x.0) {
                            *f = Some((i, cs));
                        }
                    }
                }
            });
        }
    });
    let (_, cs) = (*failed.lock().unwrap())?;
    let mut h = Headless::new(TextConfig::default()).expect("offscreen renderer");
    let (steps, err) = shrink(&mut h, state, cs, case_steps(cs), skip);
    Some(report(cs, &steps, &err))
}

#[test]
fn the_real_store_workbench_and_journal_keep_the_invariants() {
    let state = state_dir();
    let skip = Skip::from_env();
    if let Ok(one) = std::env::var("LANE_MODEL_ONE") {
        let cs: u64 = one.parse().expect("LANE_MODEL_ONE=<case seed>");
        let mut h = Headless::new(TextConfig::default()).unwrap();
        let steps = case_steps(cs);
        if let Err(e) = run_case(&mut h, state, cs, &steps, skip, true) {
            let (steps, err) = shrink(&mut h, state, cs, steps, skip);
            eprintln!("--- shrunk, once more ---");
            let _ = run_case(&mut h, state, cs, &steps, skip, true);
            panic!("{} (first: {e})", report(cs, &steps, &err));
        }
        return;
    }
    let cases = env_u64("LANE_MODEL_CASES", 100_000);
    let seed = env_u64("LANE_MODEL_SEED", 0x5eed_0008);
    let threads = env_u64("LANE_MODEL_THREADS", std::thread::available_parallelism().map_or(4, |n| n.get() as u64));
    let t0 = std::time::Instant::now();
    if std::env::var_os("LANE_MODEL_COLLECT").is_some() {
        let start = env_u64("LANE_MODEL_START", 0);
        let (n, out) = collect_many(state, seed, start, cases, threads, skip);
        eprintln!("{out}");
        if let Ok(p) = std::env::var("LANE_MODEL_OUT") {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap();
            let _ = f.write_all(out.as_bytes());
        }
        assert_eq!(n, 0, "{n} failing cases");
        return;
    }
    let failure = run_many(state, seed, cases, threads, skip);
    eprintln!("lane model: {cases} cases, seed {seed:#x}, {threads} threads, {:.1} s", t0.elapsed().as_secs_f64());
    if let Some(f) = failure {
        panic!("{f}");
    }
}

/// Like [`run_many`], but every failing case is recorded (case index, case seed, the first
/// line of its error) and one representative per distinct error class (digits stripped) is
/// shrunk. Returns the number of failing cases and the report.
fn collect_many(state: &Path, seed: u64, start: u64, cases: u64, threads: u64, skip: Skip) -> (usize, String) {
    let t0 = std::time::Instant::now();
    let next = AtomicU64::new(start);
    let fails: Mutex<Vec<(u64, u64, String)>> = Mutex::new(Vec::new());
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                let mut h = Headless::new(TextConfig::default()).expect("offscreen renderer");
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= start + cases {
                        break;
                    }
                    let cs = Rng(seed ^ i.wrapping_mul(0x2545_f491_4f6c_dd1d)).next();
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_case(&mut h, state, cs, &case_steps(cs), skip, false)));
                    let err = match r {
                        Ok(Ok(())) => continue,
                        Ok(Err(e)) => e,
                        Err(_) => {
                            h = Headless::new(TextConfig::default()).expect("offscreen renderer");
                            "PANIC in the case".to_string()
                        }
                    };
                    fails.lock().unwrap().push((i, cs, err));
                }
            });
        }
    });
    let mut fails = fails.into_inner().unwrap();
    fails.sort();
    let class = |e: &str| -> String { e.lines().next().unwrap_or("").chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).take(140).collect() };
    let mut classes: std::collections::BTreeMap<String, Vec<(u64, u64)>> = Default::default();
    for (i, cs, e) in &fails {
        classes.entry(class(e)).or_default().push((*i, *cs));
    }
    let mut out = format!("== lane model collect: seed {seed} cases {start}..{} threads {threads}: {} failing, {} classes, {:.1} s\n", start + cases, fails.len(), classes.len(), t0.elapsed().as_secs_f64());
    let mut h = Headless::new(TextConfig::default()).expect("offscreen renderer");
    for (c, v) in &classes {
        out.push_str(&format!("-- class ({} cases): {c}\n   cases: {:?}\n", v.len(), v.iter().take(12).map(|x| x.1).collect::<Vec<_>>()));
        if std::env::var_os("LANE_MODEL_NO_SHRINK").is_none() {
            let cs = v[0].1;
            let (steps, err) = shrink(&mut h, state, cs, case_steps(cs), skip);
            out.push_str(&report(cs, &steps, &err));
        }
    }
    (fails.len(), out)
}

/// The generated case `cs` (as the random run makes it) keeps the invariants.
fn case_holds(cs: u64) -> Result<(), String> {
    let state = state_dir();
    let mut h = Headless::new(TextConfig::default()).unwrap();
    run_case(&mut h, state, cs, &case_steps(cs), Skip::from_env(), std::env::var_os("LANE_MODEL_VERBOSE").is_some()).map_err(|e| report(cs, &case_steps(cs), &e))
}

/// Run `steps` on the one-document setup; Err: the violated invariant.
fn scenario(steps: &[Step]) -> Result<(), String> {
    let state = state_dir();
    let mut h = Headless::new(TextConfig::default()).unwrap();
    // A seed whose setup is: one document /w/a.txt, no extra files, no participants.
    let seed = (0u64..)
        .find(|s| {
            let mut r = Rng(s ^ 0x51ed_270b);
            r.below(10) == 0 && !r.chance(25) && !r.chance(15) && !r.chance(15)
        })
        .unwrap();
    run_case(&mut h, state, seed, steps, Skip::from_env(), std::env::var_os("LANE_MODEL_VERBOSE").is_some())
}

const RUN: Step = Step::Job(0, Plan { ext: None, fail: None, crash: None });

/// Another program writes the file at ANY point of a save (in particular
/// right after the rename into place): the document never ends "clean" over that
/// program's text, and a later Save never replaces it silently.
#[test]
fn a_write_by_another_program_at_any_point_of_a_save_is_never_adopted() {
    for at in 0..24u8 {
        for kind in [0u8, 1, 2, 3, 4] {
            let during = Step::Job(0, Plan { ext: Some((at, kind)), fail: None, crash: None });
            scenario(&[Step::Type, Step::Save, during, Step::Deliver]).unwrap_or_else(|e| panic!("other program at file operation {at} ({}): {e}", ext_words(kind)));
            // ... then type and save again at once (before any watcher event).
            scenario(&[Step::Type, Step::Save, during, Step::Deliver, Step::Type, Step::Save, RUN, Step::Deliver]).unwrap_or_else(|e| panic!("other program at file operation {at} ({}), then Save again: {e}", ext_words(kind)));
        }
    }
}

/// Type; another program changes the file; Keep My Changes; Undo; Revert
/// File; type; Save — the other program's text is never replaced without a question, and
/// Revert File shows it.
#[test]
fn keep_undo_revert_then_save_never_overwrites_the_external_text_silently() {
    let ext = Step::Ext(6, 0);
    // (Answer(1): "Keep My Changes" while the question is a dialog; a no-op once it is a
    // notification.)
    scenario(&[Step::Type, ext, Step::Watch, RUN, Step::Deliver, Step::Answer(1), Step::Undo, Step::Revert, RUN, Step::Deliver, Step::Type, Step::Save, RUN, Step::Deliver]).unwrap();
    // Without the Revert: Undo alone makes it a clean document with a pending change.
    scenario(&[Step::Type, ext, Step::Watch, RUN, Step::Deliver, Step::Answer(1), Step::Undo, Step::Type, Step::Save, RUN, Step::Deliver]).unwrap();
    // Revert File of a conflicted document with unsaved changes replaces them (its press).
    scenario(&[Step::Type, ext, Step::Watch, RUN, Step::Deliver, Step::Answer(1), Step::Revert, RUN, Step::Deliver]).unwrap();
}

/// Cancelling a write. A: its text is already on disk — never "not saved".
/// B: cancel, type, Save at once — the cancelled write never lands later, nothing is kept
/// in the folder, no false "changed on disk".
#[test]
fn a_cancelled_write_never_lands_and_a_landed_one_is_never_called_not_saved() {
    scenario(&[Step::Type, Step::Save, RUN, Step::Cancel]).unwrap();
    scenario(&[Step::Type, Step::Save, Step::Cancel, Step::Type, Step::Save, RUN, RUN, Step::Deliver]).unwrap();
    scenario(&[Step::Type, Step::Save, Step::Cancel, RUN, Step::Deliver, Step::Type, Step::Save, RUN, Step::Deliver]).unwrap();
    scenario(&[Step::Type, Step::Save, Step::Cancel, Step::Type, Step::Save, Step::Job(1, Plan::default()), RUN, Step::Deliver]).unwrap();
}

/// A Save is pending (format on save); the user deletes the file through
/// Ferrum: the pending save never brings it back.
#[test]
fn a_delete_through_ferrum_cancels_the_pending_saves_of_the_file() {
    scenario(&[Step::Type, Step::Hold, Step::Save, Step::Delete, Step::Format(0), RUN, Step::Deliver]).unwrap();
    // ... and a delete asked for while a write runs waits for it (the file is then removed).
    scenario(&[Step::Type, Step::Save, Step::Delete, RUN, Step::Deliver]).unwrap();
    // An explicit Save AFTER the delete creates the file again (the user's choice).
    scenario(&[Step::Type, Step::Delete, Step::Save, RUN, Step::Deliver]).unwrap();
}

/// A.txt -> b.txt waits for a save; a DIFFERENT b.txt appears and the user
/// renames it to c.txt: Ferrum never renames a.txt to c.txt.
#[test]
fn a_second_rename_composes_only_when_it_names_the_moved_file() {
    scenario(&[Step::Type, Step::Hold, Step::Save, Step::Rename(1), Step::Ext(1, 0), Step::RenameOther(1, 2), Step::Format(0), RUN, Step::Deliver]).unwrap();
    // The legitimate composition: nothing else is at b.txt when the user renames "b.txt"
    // (the document, as its tab already shows) to c.txt.
    scenario(&[Step::Type, Step::Hold, Step::Save, Step::Rename(1), Step::RenameOther(1, 2), Step::Format(0), RUN, Step::Deliver]).unwrap();
}

/// Another program changes the file of a document with unsaved changes while
/// the user types: no keystroke is swallowed, nothing asks until the user saves.
#[test]
fn typing_is_never_swallowed_by_the_changed_on_disk_notification() {
    scenario(&[Step::Type, Step::Ext(6, 0), Step::Watch, RUN, Step::Deliver, Step::Type, Step::Type]).unwrap();
}

/// A fixed scenario, for reading: type, save, another program writes during the save.
#[test]
fn a_plain_save_lands_and_the_document_agrees_with_its_file() {
    let state = state_dir();
    let mut h = Headless::new(TextConfig::default()).unwrap();
    let steps = [Step::Type, Step::Save, Step::Job(0, Plan::default()), Step::Deliver];
    // Variant 0: one document.
    let seed = (0..).find(|s| Rng(s ^ 0x51ed_270b).below(10) == 0).unwrap();
    run_case(&mut h, state, seed, &steps, Skip::from_env(), false).unwrap();
    let _ = json!({});
}

// ------------------------------------------------------------------------------ counterexamples
// The counterexamples (case seeds of the random run; each runs its whole
// generated case, as found).

/// "Overwrite" answered for a file the save found DELETED is "create it": a file another
/// program creates before the write is never replaced without its own question.
#[test]
fn overwrite_of_a_deleted_file_never_replaces_a_file_that_appeared() {
    case_holds(17271224588000578750).unwrap();
    // (Found after the fix: a re-read landed between the question and the answer; the answer
    // is bound to what the question said.)
    case_holds(3731198599727706701).unwrap();
}

/// F8 (CE-A): a rename onto the name a waiting Save As will write is refused; a document is
/// never left bound to a name whose file moved away.
#[test]
fn a_rename_onto_a_pending_save_as_target_is_refused() {
    case_holds(14778552644022055357).unwrap();
}

/// F7 (CE-B / CE-C): a quit stopped by a failed save leaves the external change re-read.
#[test]
fn a_quit_stopped_by_a_failed_save_keeps_the_owed_re_read() {
    case_holds(13084039981764429957).unwrap();
    case_holds(3915135634170558664).unwrap();
}

/// Counterexamples found by the random run.
#[test]
fn failed_save_as_over_a_file_leaves_no_false_changed_on_disk() {
    case_holds(10105076977779503311).unwrap();
}
#[test]
fn failed_re_read_after_undo_is_retried() {
    case_holds(6081913458468478272).unwrap();
}
#[test]
fn deleted_mark_ends_when_the_file_is_back_although_a_read_failed() {
    case_holds(14738176991211885323).unwrap();
}
#[test]
fn quit_with_a_clean_document_of_a_file_deleted_with_its_folder() {
    case_holds(9235962183070095510).unwrap();
}
#[test]
fn rename_compose_delete_cancel_then_save() {
    case_holds(10271592206862415875).unwrap();
}
#[test]
fn no_false_changed_on_disk_after_folder_delete_and_cancel() {
    case_holds(6414242889742088985).unwrap();
}

/// A failed re-read is remembered and retried at the next relevant event — the window
/// regains focus, the user saves or reverts the document (and the next watcher event).
#[test]
fn a_failed_re_read_is_retried_at_the_next_relevant_event() {
    let fail = Step::Job(0, Plan { ext: None, fail: Some((0, 1)), crash: None });
    for then in [Step::FocusLost, Step::Save, Step::Revert] {
        scenario(&[Step::Ext(6, 0), Step::Watch, fail, Step::Deliver, then]).unwrap_or_else(|e| panic!("then {}: {e}", words(&then)));
        // ... also with unsaved changes typed after the failed read.
        scenario(&[Step::Ext(6, 0), Step::Watch, fail, Step::Deliver, Step::Type, Step::Undo, then]).unwrap_or_else(|e| panic!("undo, then {}: {e}", words(&then)));
    }
}

/// Found by the random run (seed 7): a re-read failed, then Revert File read the file but was
/// stale (typed since): what it read is an observation — "changed on disk".
#[test]
fn a_stale_revert_still_observes_the_changed_file() {
    case_holds(18161244631213592215).unwrap();
}

/// Three failed re-reads in a row are shown (a notification with Retry, while the
/// re-read is owed); Retry reads again and the notification goes when a read lands.
#[test]
fn repeated_re_read_failures_are_shown_with_retry() {
    let state = state_dir();
    let mut h = Headless::new(TextConfig::default()).unwrap();
    let seed = (0u64..)
        .find(|s| {
            let mut r = Rng(s ^ 0x51ed_270b);
            r.below(10) == 0 && !r.chance(25) && !r.chance(15) && !r.chance(15)
        })
        .unwrap();
    let mut w = World::new(&mut h, seed, state, Skip::from_env(), false);
    let fail = Step::Job(0, Plan { ext: None, fail: Some((0, 1)), crash: None });
    let shown = |w: &mut World| w.wb().toasts.list.iter().any(|t| t.key.as_deref().is_some_and(|k| k.starts_with("disk.reread.")) && t.actions.iter().any(|a| a.label == "Retry"));
    for n in 1..=3 {
        assert!(!shown(&mut w), "told before {n} failures");
        for s in [Step::Ext(6, 0), Step::Watch, fail, Step::Deliver] {
            w.step(&mut h, s).unwrap();
        }
    }
    assert!(shown(&mut w), "three failed re-reads in a row are shown with Retry");
    let id = w.docs[0].id;
    w.wb().run_command(h.cx(), "workbench.files.action.rereadFromDisk", &json!({"doc": id}));
    w.settle(&mut h).unwrap();
    w.check_rest().unwrap();
    assert!(!shown(&mut w), "the notification goes when a read lands");
    drop(w.wb.take());
    let _ = std::fs::remove_dir_all(&w.jroot);
}

/// A document whose re-read of a changed file FAILED is marked at
/// once ("could not re-read", in its tab) — never clean-and-current-looking until the next
/// event — and the mark goes when a read lands.
#[test]
fn a_failed_re_read_marks_the_document_at_once() {
    let state = state_dir();
    let mut h = Headless::new(TextConfig::default()).unwrap();
    let seed = (0u64..)
        .find(|s| {
            let mut r = Rng(s ^ 0x51ed_270b);
            r.below(10) == 0 && !r.chance(25) && !r.chance(15) && !r.chance(15)
        })
        .unwrap();
    let mut w = World::new(&mut h, seed, state, Skip::from_env(), false);
    let id = w.docs[0].id;
    let fail = Step::Job(0, Plan { ext: None, fail: Some((0, 1)), crash: None });
    let title = |w: &mut World| ferrum::tabs::tab_title(&w.wb().docs, id);
    assert!(!title(&mut w).contains("could not re-read"));
    for s in [Step::Ext(6, 0), Step::Watch, fail, Step::Deliver] {
        w.step(&mut h, s).unwrap();
    }
    assert!(title(&mut w).contains("(could not re-read)"), "marked after ONE failure: {}", title(&mut w));
    w.step(&mut h, Step::FocusLost).unwrap();
    w.settle(&mut h).unwrap();
    w.check_rest().unwrap();
    assert!(!title(&mut w).contains("could not re-read"), "the mark goes when a read lands: {}", title(&mut w));
    drop(w.wb.take());
    let _ = std::fs::remove_dir_all(&w.jroot);
}

/// A folder rename waits on a lane; the user renames a.txt away
/// (that rename fails: another program took the file) and then the active b.txt to a.txt,
/// and saves. The save never writes a stray b.txt and the journal never lets the recovery
/// data go for a file that does not hold the text.
#[test]
fn save_after_a_chain_of_renames_writes_the_bound_file_only() {
    case_holds(14387945097906215356).unwrap();
}

/// The shrunk case with the active document typed into first, at every position
/// (unsaved changes: the false clean of the journal).
#[test]
fn with_typing_inserted_at_every_position() {
    let cs = 14387945097906215356;
    let state = state_dir();
    let mut h = Headless::new(TextConfig::default()).unwrap();
    let steps = vec![Step::Save, Step::RenameFolder, Step::Ext(10, 4), Step::Job(2, Plan { ext: None, fail: None, crash: None }), Step::RenameOther(0, 3), Step::Rename(0), Step::Save];
    for at in 0..=steps.len() {
        let mut v = steps.clone();
        v.insert(at, Step::Type);
        run_case(&mut h, state, cs, &v, Skip::from_env(), false).unwrap_or_else(|e| panic!("Type inserted at {at}: {}", report(cs, &v, &e)));
    }
}

/// A failed Save As (written in place half-way), then Revert File,
/// then Save As e.txt: e.txt never gets the text the user asked to revert.
#[test]
fn revert_after_a_failed_save_as_then_save_as() {
    case_holds(3360202053848126808).unwrap();
}

/// A Revert pending; the user renames a.txt to f.txt, then
/// a.txt to b.txt (composed): the document follows its file to b.txt and is never shown
/// saved at a.txt.
#[test]
fn composed_rename_behind_a_revert_rebinds_the_document() {
    case_holds(12841550419130483741).unwrap();
}
