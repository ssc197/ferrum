//! Review of a terminal chat by folder snapshot.
//!
//! The folder is snapshotted FIRST in every start ([`before_for_start`]):
//! the start waits for it, then resolves the program, asks the first-run dialog and the folder's
//! gate, and spawns at once after the gate. (Terminal in chat) The Terminal entry's start does not wait: its snapshot is taken beside it
//! ([`begin_beside`]), and Review says when the shell started before it was complete. The snapshot is compared with a new snapshot when the
//! program ends ([`ended`]) and when the user opens Review or presses Refresh ([`refresh`]).
//! Never on a timer. Every snapshot runs on the snapshot thread (`guard::snapshot_for`, the
//! turns' own starter), one at a time; the UI thread only polls the result on the wake the thread
//! sends. The list says what changed in the folder, not who changed it: no attribution, no
//! Keep, Undo or hunk action.
//!
//! Nothing of a path or a file's content is logged. A path that is shown passes
//! `pathfmt::escape` in the Review view's painter (`agent::review`), the one the turns' list uses.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use crossbeam_channel::{Receiver, TryRecvError};
use ferrum_gfx::Cx;
use serde_json::{Value, json};

use crate::agent::guard::{self, Unannounced};
use crate::agent::remote::{Snap, SnapResult};
use crate::workbench::Workbench;

/// The list's heading.
pub const HEADING: &str = "Changed since this terminal chat started \u{2014} not attributed";
/// Under the heading.
pub const NOTE: &str = "Other chats, other programs and you may have made some of these.";
/// The first row when a snapshot was partial.
pub const PARTIAL_TEXT: &str = "This folder is too large to compare completely; some changes may be missing.";
/// No "before" snapshot could be taken: the start is refused (a message is never sent without its
/// snapshot either).
pub const NO_SNAPSHOT_TEXT: &str = "Ferrum could not take the snapshot of this folder that Review compares against, so the terminal agent was not started.";
/// A chat that was never compared.
pub const NOT_COMPARED_TEXT: &str = "The folder was not compared yet. Choose Refresh to compare it now.";
/// A chat with nothing to compare (not started, or a past chat).
pub const NO_SNAPSHOT_YET_TEXT: &str = "No snapshot of the folder was taken for this chat.";
/// A chat whose snapshot the cap dropped ([`KEPT`]): its last list stays, without Refresh.
pub const DROPPED_TEXT: &str = "The snapshot for this chat was dropped to save memory. This list is the last comparison; it cannot be refreshed.";
/// The same before any comparison: the cap, or
/// a remote host that bounds its snapshots, dropped it.
pub const DROPPED_EARLY_TEXT: &str = "The snapshot for this chat was dropped to save memory before the folder was compared, so it cannot be compared now.";
/// The chat's "before" snapshot is an earlier connection's
/// over its last list, without Refresh.
pub const STALE_TEXT: &str = "The connection to the remote host was replaced, so this folder can no longer be compared with the snapshot taken when this chat started. This list is the last comparison; it cannot be refreshed.";
/// The same when it was never compared (it was running when the connection dropped).
pub const STALE_EARLY_TEXT: &str = "The connection to the remote host was replaced before this chat's folder was compared, so it cannot be compared now.";
/// The run's "before" snapshot is the folder's last one, not one taken for its start (a terminal chat's own sentence; the turns keep `agent::review::APPROX_TEXT`).
pub const APPROX_TEXT: &str = "This folder's file system does not report changes (a WSL or network folder opened from Windows), so the start did not wait for a new snapshot: the comparison starts from Ferrum's last snapshot of the folder, and changes made before this chat started may be listed too. Reopen the folder in WSL for exact, fast snapshots.";
/// A comparison is running.
pub const COMPARING_TEXT: &str = "Comparing the folder\u{2026}";
/// Compared; nothing differs.
pub const NO_CHANGES_TEXT: &str = "No changes in this folder since the chat started.";

/// (Terminal in chat) The first row of the list of a
/// Terminal entry's chat whose shell started before its "before" snapshot was complete.
pub const AHEAD_TEXT: &str = "This chat started before Ferrum finished its snapshot of this folder: changes from its first moments may be missing.";
/// (Terminal in chat) The shell ended before the snapshot beside its start was complete: that
/// snapshot would be taken after the end, so nothing is compared with it ([`beside_arrived`]).
pub const ENDED_FIRST_TEXT: &str = "This chat ended before Ferrum finished its snapshot of this folder, so its changes cannot be listed.";
/// (Terminal in chat) The list under [`AHEAD_TEXT`] is empty: only what Ferrum's snapshot did not
/// already hold is compared, so it never says "no changes".
pub const AHEAD_NONE_TEXT: &str = "No changes found since Ferrum's snapshot of this folder.";
/// (Terminal in chat) The snapshot beside the start is still on its way.
pub const TAKING_TEXT: &str = "Ferrum is taking its snapshot of this folder\u{2026}";

/// The chat's state line while its start waits for the folder's "before" snapshot: Stop ends the wait.
pub const WAIT_TEXT: &str = "Comparing the folder before the start\u{2026}";
/// The "before" snapshots kept for comparisons (as the turns keep theirs): the oldest ended
/// chat's goes first; a running chat's and a start's never.
const KEPT: usize = 8;

/// What differs in the folder between the chat's start and `at_ms`.
#[derive(Clone, Debug)]
pub struct Changes {
    /// Control files first, then by path (`manifest::diff`'s order).
    pub rows: Vec<Unannounced>,
    /// The rows that are directories now (no Open File for them).
    pub dirs: BTreeSet<PathBuf>,
    /// A snapshot was over the entry or time bound: some changes may be missing.
    pub partial: bool,
    /// The program started before its "before" snapshot was complete: what it did in
    /// its first moments may be in that snapshot already ([`AHEAD_TEXT`]).
    pub ahead: bool,
    pub at_ms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Before,
    /// (Terminal in chat) The "before" snapshot of a Terminal entry's start, taken
    /// beside it: the start never waits for it ([`begin_beside`]).
    Beside,
    After,
}

/// The "before" snapshot of a run of a chat's program.
struct Entry {
    /// The folder the "before" snapshot is of: nothing is compared in another one.
    root: PathBuf,
    /// The start this snapshot was taken for ([`Review::seq`]): only an after-snapshot queued for
    /// the same start is written into this entry (an earlier run's is not).
    start: u64,
    /// The program of this start runs: the cap never drops its snapshot.
    running: bool,
    /// When the program ended ([`Review::seq`]): the cap drops the oldest ended first.
    ended: u64,
    /// Refresh was pressed while this entry's after-snapshot ran: one more runs after it.
    again: bool,
    /// `None`: the cap dropped it to save memory; `changes` stays, nothing is compared again.
    before: Option<Snap>,
    /// The "before" snapshot was the folder's last one (`Snap::approx`), kept past a drop.
    approx: bool,
    /// The "before" snapshot was over its bound (`Snap::truncated`), kept past a drop.
    truncated: bool,
    /// The program started before this snapshot was complete ([`AHEAD_TEXT`]).
    ahead: bool,
    changes: Option<Changes>,
}

/// The "before" snapshot of a start that has not spawned yet: taken FIRST, then the program is
/// resolved and the folder's gate asked, and the spawn takes it ([`started`]).
struct Held {
    root: PathBuf,
    /// The connection the snapshot was taken on (`Host::generation`: a remote snapshot's slot
    /// is that server's).
    generation: u64,
    start: u64,
    before: Snap,
}

/// A Terminal entry's chat whose shell runs while its "before" snapshot is still on its
/// way: the snapshot, when it comes, becomes the run's ([`beside_arrived`]).
struct Beside {
    root: PathBuf,
    /// The start the snapshot is for.
    start: u64,
    /// The connection it was asked on (`Host::generation`, as [`Job::generation`]).
    generation: u64,
    /// The shell ended meanwhile ([`Review::seq`]): compared as soon as the snapshot comes.
    ended: Option<u64>,
}

struct Job {
    chat: String,
    /// The start the snapshot is for.
    start: u64,
    /// The connection it was asked on.
    generation: u64,
    kind: Kind,
    rx: Receiver<SnapResult>,
}

/// `TermChats::review`.
#[derive(Default)]
pub struct Review {
    entries: BTreeMap<String, Entry>,
    /// The starts that have their "before" snapshot and have not spawned yet.
    held: BTreeMap<String, Held>,
    /// The Terminal entry's chats that run ahead of their "before" snapshot.
    beside: BTreeMap<String, Beside>,
    /// (Terminal in chat) The Terminal entry's chats whose last run ended before its snapshot came
    /// ([`ENDED_FIRST_TEXT`]); per run: every start clears it.
    ended_first: BTreeSet<String>,
    job: Option<Job>,
    queue: VecDeque<(String, Kind, u64)>,
    /// Remote "before" snapshots let go: their slots are released on the host they are on
    /// (only that one: [`pump`]).
    released: Vec<Snap>,
    /// The starts and the ends, numbered (see [`Entry::start`] and [`Entry::ended`]).
    seq: u64,
    /// Snapshots completed (before and after), `counts.snapshots`.
    pub snapshots: u64,
}

impl Review {
    fn waiting(&self, chat: &str, kind: Kind) -> bool {
        self.job.as_ref().is_some_and(|j| j.chat == chat && j.kind == kind) || self.queue.iter().any(|(c, k, _)| c == chat && *k == kind)
    }

    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }
}

/// What the start does about its "before" snapshot.
pub(super) enum Before {
    /// Taken: the start goes on (the program is resolved, the dialog and the gate asked).
    Ready,
    /// On its way: the start is entered again on the wake that brings it ([`before_arrived`]).
    Wait,
    /// Cannot be taken: the start ends with this sentence.
    Failed(&'static str),
}

/// The snapshot before the start of `chat`, the first step of every start: the folder's walk never sits between the folder's gate and the spawn (the program's
/// resolution does: `termchat::start`, which Stop can end). A folder
/// whose file system reports no changes (a WSL share opened from Windows) uses the last complete
/// snapshot, as a message does (no walk of 22 to 45 s in front of the start).
pub(super) fn before_for_start(wb: &mut Workbench, chat: &str) -> Before {
    let root = crate::agent::root(wb);
    let generation = wb.host.generation();
    let t = &mut wb.agent.term.review;
    if let Some(h) = t.held.get(chat) {
        // a start that began before a reconnect (its program shown and
        // its gate asked on the connection of then) is withdrawn: nothing of it goes on
        if h.generation != generation {
            let s = t.held.remove(chat).map(|h| h.before);
            drop_snap(t, s);
            return Before::Failed(super::WITHDRAWN_TEXT);
        }
        if Some(&h.root) == root.as_ref() {
            return Before::Ready;
        }
        let s = t.held.remove(chat).map(|h| h.before);
        drop_snap(t, s);
    }
    if t.waiting(chat, Kind::Before) {
        return Before::Wait;
    }
    let Some(root) = root else { return Before::Failed(NO_SNAPSHOT_TEXT) };
    let start = wb.agent.term.review.next();
    // tests (a debug build's scripted run only; a release binary holds no such
    // name): every start takes a snapshot of its own, never the folder's last one, so a kept
    // screen's Start Again on a slow folder waits for its walk
    #[cfg(debug_assertions)]
    let own = wb.start.test_mode && std::env::var_os("FERRUM_TEST_TERMINAL_FRESH_BEFORE").is_some();
    #[cfg(not(debug_assertions))]
    let own = false;
    if !own && let Some(before) = guard::ready_before_snapshot(wb) {
        wb.agent.term.review.held.insert(chat.to_string(), Held { root, generation, start, before });
        return Before::Ready;
    }
    wb.agent.term.review.queue.push_back((chat.to_string(), Kind::Before, start));
    pump(wb);
    if wb.agent.term.review.waiting(chat, Kind::Before) { Before::Wait } else { Before::Failed(NO_SNAPSHOT_TEXT) }
}

/// (Terminal in chat) The "before" snapshot of the
/// start of the Terminal entry's chat `chat`, taken BESIDE the start: the snapshot thread walks
/// the folder while the shell is looked for and started, and nothing waits for it. Taken by the
/// spawn: the run has it ([`started`]); still on its way at the spawn: the run is ahead of it,
/// and Review says so ([`AHEAD_TEXT`]). A snapshot that cannot be taken leaves the run without
/// one (Review: [`NO_SNAPSHOT_YET_TEXT`]); the shell runs anyway. Nothing is hooked into what
/// is typed.
pub(super) fn begin_beside(wb: &mut Workbench, chat: &str) {
    let Some(root) = crate::agent::root(wb) else { return };
    let generation = wb.host.generation();
    let t = &mut wb.agent.term.review;
    // what an earlier start of this chat left of its own snapshot
    let s = t.held.remove(chat).map(|h| h.before);
    drop_snap(t, s);
    t.beside.remove(chat);
    t.ended_first.remove(chat);
    t.queue.retain(|(c, k, _)| !(c == chat && *k == Kind::Beside));
    if t.job.as_ref().is_some_and(|j| j.chat == chat && j.kind == Kind::Beside) {
        // (its thread finishes and its send fails: nothing of it is used)
        t.job = None;
    }
    let start = t.next();
    // tests (a debug build's scripted run only; a release binary holds no such name): every start
    // takes a snapshot of its own, as `before_for_start`
    #[cfg(debug_assertions)]
    let own = wb.start.test_mode && std::env::var_os("FERRUM_TEST_TERMINAL_FRESH_BEFORE").is_some();
    #[cfg(not(debug_assertions))]
    let own = false;
    if !own && let Some(before) = guard::ready_before_snapshot(wb) {
        wb.agent.term.review.held.insert(chat.to_string(), Held { root, generation, start, before });
        // (another chat's snapshot waits behind the one dropped above, if one was)
        pump(wb);
        return;
    }
    wb.agent.term.review.queue.push_back((chat.to_string(), Kind::Beside, start));
    pump(wb);
}

/// The start the "before" snapshot on its way for `chat` is for (taken beside it).
fn beside_start(t: &Review, chat: &str) -> Option<u64> {
    t.job.as_ref().filter(|j| j.chat == chat && j.kind == Kind::Beside).map(|j| j.start).or_else(|| t.queue.iter().find(|(c, k, _)| c == chat && *k == Kind::Beside).map(|(_, _, s)| *s))
}

/// Does `chat`'s run (or the run it is ahead of) start before its snapshot was
/// complete? Review says so ([`AHEAD_TEXT`]).
pub fn ahead(wb: &Workbench, chat: &str) -> bool {
    let t = &wb.agent.term.review;
    t.beside.contains_key(chat) || t.entries.get(chat).is_some_and(|e| e.ahead)
}

/// (Terminal in chat) Did `chat`'s last run end before its snapshot came, so nothing was compared
/// ([`ENDED_FIRST_TEXT`])?
pub fn ended_first(wb: &Workbench, chat: &str) -> bool {
    wb.agent.term.review.ended_first.contains(chat)
}

/// (Terminal in chat) Is the snapshot beside `chat`'s start still on its way ([`TAKING_TEXT`])?
pub fn taking(wb: &Workbench, chat: &str) -> bool {
    beside_start(&wb.agent.term.review, chat).is_some()
}

/// Does the start of `chat` hold its "before" snapshot of this folder (the spawn's last check)?
pub(super) fn holds(wb: &Workbench, chat: &str) -> bool {
    let root = crate::agent::root(wb);
    wb.agent.term.review.held.get(chat).is_some_and(|h| Some(&h.root) == root.as_ref())
}

/// Is a "before" snapshot of `chat` on its way (the start must not be started a second time)?
pub fn waiting_for_before(wb: &Workbench, chat: &str) -> bool {
    wb.agent.term.review.waiting(chat, Kind::Before)
}

/// The chat whose snapshot is being taken now (dump-state).
pub fn job_chat(wb: &Workbench) -> Option<&str> {
    wb.agent.term.review.job.as_ref().map(|j| j.chat.as_str())
}

/// A snapshot is a whole folder's entries (tens of MB on a large folder): freed off the UI thread.
fn free_snap(old: Option<Snap>) {
    if let Some(s) = old
        && s.local.is_some()
    {
        let _ = std::thread::Builder::new().name("ferrum-agent-free".into()).spawn(move || {
            drop(s);
            ferrum_platform::process::trim_heap();
        });
    }
}

/// A "before" snapshot let go: a remote one's slot is released on its host ([`pump`]), this
/// machine's is freed.
fn drop_snap(t: &mut Review, old: Option<Snap>) {
    match old {
        Some(s) if s.slot.is_some() => t.released.push(s),
        old => free_snap(old),
    }
}

fn free(t: &mut Review, old: Option<Entry>) {
    drop_snap(t, old.and_then(|e| e.before));
}

/// Is `e`'s "before" snapshot another agent host's than the window's now (it was taken
/// before a reconnect or before the host's channel was opened again)? Its slot means nothing on
/// the host of now, or names another snapshot: it is never compared there.
fn stale_entry(wb: &Workbench, e: &Entry) -> bool {
    // (an agent host of an earlier connection that was not replaced yet is not the host of now)
    let now = crate::agent::hostfs::remote(wb).filter(|r| r.generation == wb.host.generation()).map(|r| r.id);
    e.before.as_ref().is_some_and(|b| b.slot.is_some() && now != Some(b.host))
}

/// Is `chat`'s "before" snapshot another agent host's (see [`stale_entry`])? Its last list stays;
/// it is not compared again (no Refresh).
pub fn stale(wb: &Workbench, chat: &str) -> bool {
    wb.agent.term.review.entries.get(chat).is_some_and(|e| stale_entry(wb, e))
}

/// At most [`KEPT`] "before" snapshots: the oldest ended chat's goes first; a running chat's is
/// never dropped. only the snapshot goes: the chat's last list stays, and
/// its Review says the snapshot was dropped.
fn cap(wb: &mut Workbench) {
    let t = &mut wb.agent.term.review;
    while t.entries.values().filter(|e| e.before.is_some()).count() > KEPT {
        let Some(k) = t.entries.iter().filter(|(_, e)| !e.running && e.before.is_some()).min_by_key(|(_, e)| e.ended).map(|(k, _)| k.clone()) else { break };
        let s = t.entries.get_mut(&k).and_then(|e| e.before.take());
        drop_snap(t, s);
    }
}

/// The program of terminal chat `chat` was started (`termchat::spawn`, right after the process
/// began): the start's "before" snapshot is the run's; what the last comparison said is gone.
pub fn started(wb: &mut Workbench, chat: &str) {
    let root = crate::agent::root(wb);
    let shell = super::chat_is_shell(wb, chat);
    let now = wb.host.generation();
    let t = &mut wb.agent.term.review;
    t.ended_first.remove(chat);
    if let Some(h) = t.held.remove(chat) {
        let (approx, truncated) = (h.before.approx, h.before.truncated);
        let old = t.entries.insert(chat.to_string(), Entry { root: h.root, start: h.start, running: true, ended: 0, again: false, before: Some(h.before), approx, truncated, ahead: false, changes: None });
        free(t, old);
        cap(wb);
        flush_released(wb);
    } else if let Some(start) = beside_start(t, chat) {
        // the Terminal entry's shell runs ahead of its snapshot: an earlier run's list
        // is not this one's
        let old = t.entries.remove(chat);
        free(t, old);
        if let Some(root) = root {
            let asked = t.job.as_ref().filter(|j| j.chat == chat && j.kind == Kind::Beside).map_or(now, |j| j.generation);
            t.beside.insert(chat.to_string(), Beside { root, start, generation: asked, ended: None });
        }
        flush_released(wb);
    } else if shell {
        // its snapshot could not be taken: no earlier run's list stands for this one
        let old = t.entries.remove(chat);
        free(t, old);
        flush_released(wb);
    }
    wb.agent.chat_dirty = true;
}

/// The start of `chat` is over without a spawn (it failed, was stopped or withdrawn): its
/// "before" snapshot, and one on its way, are dropped (a later start takes a new one).
pub(super) fn start_over(wb: &mut Workbench, chat: &str) {
    let t = &mut wb.agent.term.review;
    let s = t.held.remove(chat).map(|h| h.before);
    drop_snap(t, s);
    t.queue.retain(|(c, k, _)| !(c == chat && matches!(k, Kind::Before | Kind::Beside)));
    t.beside.remove(chat);
    t.ended_first.remove(chat);
    flush_released(wb);
    let t = &mut wb.agent.term.review;
    if t.job.as_ref().is_some_and(|j| j.chat == chat && matches!(j.kind, Kind::Before | Kind::Beside)) {
        // (its thread finishes and its send fails: nothing of it is used)
        t.job = None;
        pump(wb);
    }
}

/// The program of terminal chat `chat` ended: it exited, was stopped, or its session was lost.
/// The "after" snapshot and the comparison run on the snapshot thread.
pub fn ended(wb: &mut Workbench, chat: &str) {
    let t = &mut wb.agent.term.review;
    let n = t.next();
    if let Some(e) = t.entries.get_mut(chat) {
        e.running = false;
        e.ended = n;
    }
    // a shell that ended ahead of its snapshot is compared when the snapshot comes
    if let Some(b) = t.beside.get_mut(chat) {
        b.ended = Some(n);
    }
    refresh(wb, chat);
}

/// Compare the folder with the chat's "before" snapshot now (the Refresh button, opening Review,
/// the end of the program): one snapshot on the thread. A request while one for the chat is
/// queued is that one; while one runs, one more runs after it (never a queue).
pub fn refresh(wb: &mut Workbench, chat: &str) {
    if !super::on(wb) {
        return;
    }
    // a chat whose snapshot is another agent host's is not compared again
    if stale(wb, chat) {
        return;
    }
    let t = &mut wb.agent.term.review;
    // a chat whose snapshot was dropped is not compared again
    let Some(start) = t.entries.get(chat).filter(|e| e.before.is_some()).map(|e| e.start) else { return };
    if t.queue.iter().any(|(c, k, _)| c == chat && *k == Kind::After) {
        return;
    }
    if t.job.as_ref().is_some_and(|j| j.chat == chat && j.kind == Kind::After && j.start == start) {
        if let Some(e) = t.entries.get_mut(chat) {
            e.again = true;
        }
        return;
    }
    t.queue.push_back((chat.to_string(), Kind::After, start));
    pump(wb);
}

/// The slots let go go to their own host's list (`RemoteAgents::release` checks the
/// host; with none open now they went with their channel), which the next snapshot message of
/// any kind carries (a start's "before" is one, so the list never outgrows the chats let go since
/// the last start). Called where a snapshot is let go, not only before the next
/// snapshot of a terminal chat.
fn flush_released(wb: &mut Workbench) {
    if !wb.agent.term.review.released.is_empty() {
        let gone = std::mem::take(&mut wb.agent.term.review.released);
        if let Some(r) = crate::agent::hostfs::remote(wb) {
            for s in &gone {
                r.release(s);
            }
        }
    }
}

/// Start the next queued snapshot when none runs.
fn pump(wb: &mut Workbench) {
    flush_released(wb);
    while wb.agent.term.review.job.is_none() {
        let Some((chat, kind, start)) = wb.agent.term.review.queue.pop_front() else { return };
        let before = match kind {
            Kind::Before | Kind::Beside => None,
            Kind::After => {
                let root = crate::agent::root(wb);
                // queued before a reconnect: not sent to the host of now
                if wb.agent.term.review.entries.get(&chat).is_some_and(|e| stale_entry(wb, e)) {
                    continue;
                }
                let t = &mut wb.agent.term.review;
                match t.entries.get(&chat) {
                    Some(e) if e.start == start && Some(&e.root) == root.as_ref() => match &e.before {
                        // its snapshot may have been dropped meanwhile
                        Some(b) => Some(b.clone()),
                        None => continue,
                    },
                    // the folder was switched since: nothing of this chat is compared in another folder
                    Some(e) if e.start == start => {
                        let old = t.entries.remove(&chat);
                        free(t, old);
                        continue;
                    }
                    // another run's (or none): not compared
                    _ => continue,
                }
            }
        };
        // tests (a debug build's scripted run only; a release binary holds no such
        // name): the "before" snapshot of a Terminal entry's start cannot be taken
        #[cfg(debug_assertions)]
        let no_snapshot = kind == Kind::Beside && wb.start.test_mode && std::env::var_os("FERRUM_TEST_TERMINAL_NO_SNAPSHOT").is_some();
        #[cfg(not(debug_assertions))]
        let no_snapshot = false;
        let rx = if no_snapshot { None } else { guard::snapshot_for(wb, before, kind == Kind::After) };
        match rx {
            Some(rx) => wb.agent.term.review.job = Some(Job { chat, start, generation: wb.host.generation(), kind, rx }),
            None => match kind {
                Kind::Before => super::fail(wb, &chat, NO_SNAPSHOT_TEXT),
                // the shell runs (or starts) without one: Review says so
                Kind::Beside => beside_failed(wb, &chat, start),
                Kind::After => {}
            },
        }
    }
}

/// A snapshot finished (on its wake). True when something shown changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let Some(job) = &wb.agent.term.review.job else { return false };
    let result = match job.rx.try_recv() {
        Ok(r) => r,
        Err(TryRecvError::Empty) => return false,
        Err(TryRecvError::Disconnected) => Err("the snapshot thread ended".into()),
    };
    let Job { chat, start, generation, kind, .. } = wb.agent.term.review.job.take().expect("job");
    match kind {
        Kind::Before => before_arrived(wb, cx, &chat, start, generation, result),
        Kind::Beside => beside_arrived(wb, &chat, start, generation, result),
        Kind::After => after_arrived(wb, &chat, start, result),
    }
    pump(wb);
    wb.agent.chat_dirty = true;
    true
}

/// The "before" snapshot of the start of `chat` arrived: the start is entered again from its
/// first step (`termchat::start`): the feature, the limit, the program resolved anew, the first-run
/// dialog, the folder's gate (a fresh scan), then the spawn, all after the snapshot.
fn before_arrived(wb: &mut Workbench, cx: &mut Cx, chat: &str, start: u64, generation: u64, result: SnapResult) {
    // the start was withdrawn (a folder switch, the feature off, the chat deleted, Stop) while it
    // waited: its job was dropped then, so this is a start that still waits
    let waits = wb.agent.term.chats.iter().find(|c| c.id == chat && matches!(c.state, super::State::Confirming | super::State::Gating)).map(|c| c.resumed);
    let root = crate::agent::root(wb);
    match result {
        Ok((snap, _)) => {
            wb.agent.term.review.snapshots += 1;
            match (root, waits) {
                (Some(root), Some(resume)) => {
                    // `snap.missed` (a nested instruction file or `.claude/`
                    // folder the gate's cached search had not found) is honoured without a step
                    // here: the snapshot's thread forgot that search (guard.rs `local_snapshot`),
                    // and this start's gate scan runs after the snapshot, so it searches anew.
                    // Nothing of the gate is cleared here: its state is keyed by agent, and a pass
                    // in flight of another chat of the same agent is that chat's.
                    wb.agent.term.review.held.insert(chat.to_string(), Held { root, generation, start, before: snap });
                    super::start(wb, cx, chat, resume);
                }
                (None, Some(_)) => {
                    drop_snap(&mut wb.agent.term.review, Some(snap));
                    super::fail(wb, chat, NO_SNAPSHOT_TEXT);
                }
                _ => drop_snap(&mut wb.agent.term.review, Some(snap)),
            }
        }
        Err(e) => {
            // (the reason is the remote host's or the thread's: no path, no content)
            log::warn!("terminal chat snapshot failed: {e}");
            if waits.is_some() {
                super::fail(wb, chat, NO_SNAPSHOT_TEXT);
            }
        }
    }
}

/// The "before" snapshot taken beside the start of the Terminal entry's chat `chat`
/// arrived: before the spawn, the start holds it (the run has it, no note); after it, the running
/// (or ended) shell's run gets it, marked ahead; a chat that went, or another start's, drops it.
fn beside_arrived(wb: &mut Workbench, chat: &str, start: u64, generation: u64, result: SnapResult) {
    let root = crate::agent::root(wb);
    let now = wb.host.generation();
    let starting = wb.agent.term.chats.iter().any(|c| c.id == chat && c.state == super::State::Confirming);
    match result {
        Ok((snap, _)) => {
            wb.agent.term.review.snapshots += 1;
            let t = &mut wb.agent.term.review;
            match t.beside.get(chat).map(|b| (b.start == start, Some(&b.root) == root.as_ref())) {
                Some((true, true)) => {
                    let Some(b) = t.beside.remove(chat) else { return };
                    // a reconnect happened since the run began (or the job asked): that slot is
                    // another connection's, nothing is compared with it (Review: no snapshot)
                    if !beside_same_connection(b.generation, generation, now) {
                        drop_snap(t, Some(snap));
                        wb.agent.chat_dirty = true;
                        return;
                    }
                    // (Terminal in chat) the shell ended already: this snapshot is of a folder
                    // the chat has finished with, so comparing it would call its work "before"
                    // and miss it. Nothing is compared; Review says so.
                    if b.ended.is_some() {
                        t.ended_first.insert(chat.to_string());
                        drop_snap(t, Some(snap));
                        return;
                    }
                    let (approx, truncated) = (snap.approx, snap.truncated);
                    let entry = Entry { root: b.root, start, running: true, ended: 0, again: false, before: Some(snap), approx, truncated, ahead: true, changes: None };
                    let old = t.entries.insert(chat.to_string(), entry);
                    free(t, old);
                    cap(wb);
                }
                // the folder was switched since: nothing of it is compared in another folder
                Some((true, false)) => {
                    t.beside.remove(chat);
                    drop_snap(t, Some(snap));
                }
                // another start's
                Some((false, _)) => drop_snap(t, Some(snap)),
                None => match root {
                    // the shell was not started yet: its start holds it
                    Some(root) if starting => {
                        t.held.insert(chat.to_string(), Held { root, generation, start, before: snap });
                    }
                    _ => drop_snap(t, Some(snap)),
                },
            }
        }
        Err(e) => {
            // (the reason is the remote host's or the thread's: no path, no content)
            log::warn!("terminal chat snapshot failed: {e}");
            beside_failed(wb, chat, start);
        }
    }
}

/// Is a snapshot taken beside a start still the run's: the connection the run recorded
/// (`recorded`), the one the job asked on (`asked`) and the one of now are the same? A remote
/// snapshot is a slot of ONE connection's server (see [`stale_entry`]).
fn beside_same_connection(recorded: u64, asked: u64, now: u64) -> bool {
    recorded == asked && asked == now
}

/// The snapshot beside the start of `chat` (`start`) could not be taken: its run has
/// none; the shell is not touched.
fn beside_failed(wb: &mut Workbench, chat: &str, start: u64) {
    let t = &mut wb.agent.term.review;
    if t.beside.get(chat).is_some_and(|b| b.start == start) {
        t.beside.remove(chat);
    }
    wb.agent.chat_dirty = true;
}

fn after_arrived(wb: &mut Workbench, chat: &str, start: u64, result: SnapResult) {
    match result {
        Ok((after, diff)) => {
            wb.agent.term.review.snapshots += 1;
            free_snap(Some(after));
            // only into the run it was taken for (an earlier run's comparison is not this one's)
            let Some(e) = wb.agent.term.review.entries.get_mut(chat).filter(|e| e.start == start) else { return };
            // a remote host that no longer holds the "before" snapshot (it bounds
            // its snapshots) answers "not compared": the last list stays, the snapshot is gone
            // as if the cap dropped it (no Refresh)
            if diff.is_none() && e.before.as_ref().is_some_and(|b| b.slot.is_some()) {
                e.before = None;
                e.again = false;
                return;
            }
            e.changes = diff.map(|(d, partial)| Changes {
                dirs: d.iter().filter(|d| d.after.is_some_and(|s| s.kind == 'd')).map(|d| d.path.clone()).collect(),
                rows: d.into_iter().map(|d| Unannounced { path: d.path, change: d.change.as_str(), dangerous: d.dangerous, saved: None }).collect(),
                partial: partial || e.truncated,
                ahead: e.ahead,
                at_ms: ferrum_agent::util::now_ms() as i64,
            });
            if std::mem::take(&mut e.again) {
                wb.agent.term.review.queue.push_back((chat.to_string(), Kind::After, start));
            }
        }
        Err(e) => log::warn!("terminal chat snapshot failed: {e}"),
    }
}

/// The last comparison of `chat` (`None`: none yet).
pub fn changes<'a>(wb: &'a Workbench, chat: &str) -> Option<&'a Changes> {
    wb.agent.term.review.entries.get(chat)?.changes.as_ref()
}

/// Does `chat` have a "before" snapshot (is a comparison possible)?
pub fn has_snapshot(wb: &Workbench, chat: &str) -> bool {
    // Another host's snapshot is not one to compare with
    wb.agent.term.review.entries.get(chat).is_some_and(|e| e.before.is_some() && !stale_entry(wb, e))
}

/// Was the "before" snapshot of `chat`'s run dropped by the cap (its last list is kept)?
pub fn dropped(wb: &Workbench, chat: &str) -> bool {
    wb.agent.term.review.entries.get(chat).is_some_and(|e| e.before.is_none())
}

/// Is a comparison of `chat` running or queued?
pub fn comparing(wb: &Workbench, chat: &str) -> bool {
    wb.agent.term.review.waiting(chat, Kind::After)
}

/// The count on the Review tab: the rows of the last comparison.
pub fn count(wb: &Workbench, chat: &str) -> usize {
    changes(wb, chat).map_or(0, |c| c.rows.len())
}

/// Is the "before" snapshot of `chat`'s run the folder's last complete one, not one taken for
/// its start (a folder whose file system does not report changes)? Review says so.
pub fn approx(wb: &Workbench, chat: &str) -> bool {
    wb.agent.term.review.entries.get(chat).is_some_and(|e| e.approx)
}

/// Chat `chat` is gone (deleted): its snapshots are dropped, a snapshot of it that is still on
/// its way is not used (its job is dropped: a later snapshot does not wait behind it).
pub fn forget(wb: &mut Workbench, chat: &str) {
    let t = &mut wb.agent.term.review;
    let old = t.entries.remove(chat);
    let s = t.held.remove(chat).map(|h| h.before);
    drop_snap(t, s);
    t.queue.retain(|(c, _, _)| c != chat);
    t.beside.remove(chat);
    t.ended_first.remove(chat);
    free(t, old);
    flush_released(wb);
    let t = &mut wb.agent.term.review;
    if t.job.as_ref().is_some_and(|j| j.chat == chat) {
        t.job = None;
        pump(wb);
    }
}

/// Every chat is gone (a folder switch, the feature off, `agent::stop_all`). A snapshot still on
/// its way is dropped: its thread ends when its walk does (a walk is bounded by the snapshot's
/// entry bound, it has no cancel), its result is not used, and a later start, also in another
/// folder (another tracker), does not wait behind it.
pub fn forget_all(wb: &mut Workbench) {
    let t = &mut wb.agent.term.review;
    let old: Vec<Entry> = std::mem::take(&mut t.entries).into_values().collect();
    let held: Vec<Held> = std::mem::take(&mut t.held).into_values().collect();
    t.beside.clear();
    t.ended_first.clear();
    t.queue.clear();
    t.job = None;
    // released on the host they are on: the feature Terminal agents off keeps the
    // channel (Agents stays on); a folder or host switch closes it right after (nothing is lost)
    for e in old {
        drop_snap(t, e.before);
    }
    for h in held {
        drop_snap(t, Some(h.before));
    }
    flush_released(wb);
}

/// `/agent/terminal/chats[i]/review`: the rows of the last comparison (paths relative to the
/// folder where they are inside it, every control and bidi character escaped), `null` before the
/// first one.
pub fn dump(wb: &Workbench, chat: &str) -> Value {
    let Some(c) = changes(wb, chat) else { return Value::Null };
    let root = crate::agent::hostfs::root_display(wb);
    json!({
        "rows": c.rows.iter().map(|u| json!({
            "path": crate::pathfmt::escape(&crate::agent::review::rel_of(root.as_deref(), &u.path)),
            "change": u.change,
            "dangerous": u.dangerous,
        })).collect::<Vec<_>>(),
        "partial": c.partial,
        "ahead": c.ahead,
        "at": c.at_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::beside_same_connection;

    #[test]
    fn a_snapshot_beside_the_start_is_the_runs_only_on_its_own_connection() {
        assert!(beside_same_connection(0, 0, 0), "a local window");
        assert!(beside_same_connection(2, 2, 2));
        assert!(!beside_same_connection(1, 1, 2), "a reconnect since the job asked");
        assert!(!beside_same_connection(1, 2, 2), "the run began on another connection");
        assert!(!beside_same_connection(2, 1, 2), "the job asked on another one");
    }
}
