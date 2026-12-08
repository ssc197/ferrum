//! Review of a terminal chat by folder snapshot
//!
//! The folder is snapshotted BEFORE the program starts ([`before_for_spawn`]: the spawn waits for
//! it, as a message waits for its turn's snapshot), and compared with a new snapshot when the
//! program ends ([`ended`]) and when the user opens Review or presses Refresh ([`refresh`]).
//! Never on a timer. Every snapshot runs on the snapshot thread (`guard::snapshot_for`, the
//! turns' own starter), one at a time; the UI thread only polls the result on the wake the thread
//! sends. The list says what changed in the folder, not who changed it: no attribution, no
//! Keep, Undo or hunk action.
//!
//! Nothing of a path or a file's content is logged. A path that is shown passes
//! `pathfmt::escape` in the Review view's painter (`agent::review`), the one the turns' list uses.

use std::collections::{BTreeMap, VecDeque};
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
/// A comparison is running.
pub const COMPARING_TEXT: &str = "Comparing the folder\u{2026}";
/// Compared; nothing differs.
pub const NO_CHANGES_TEXT: &str = "No changes in this folder since the chat started.";

/// What differs in the folder between the chat's start and `at_ms`.
#[derive(Clone, Debug)]
pub struct Changes {
    /// Control files first, then by path (`manifest::diff`'s order).
    pub rows: Vec<Unannounced>,
    /// A snapshot was over the entry or time bound: some changes may be missing.
    pub partial: bool,
    pub at_ms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Before,
    After,
}

struct Entry {
    /// The folder the "before" snapshot is of: nothing is compared in another one.
    root: PathBuf,
    before: Snap,
    changes: Option<Changes>,
}

struct Job {
    chat: String,
    kind: Kind,
    rx: Receiver<SnapResult>,
}

/// `TermChats::review`.
#[derive(Default)]
pub struct Review {
    entries: BTreeMap<String, Entry>,
    job: Option<Job>,
    queue: VecDeque<(String, Kind)>,
    /// The chat whose "before" snapshot just arrived: the spawn it was taken for takes it.
    fresh: Option<String>,
    /// Snapshots completed (before and after), `counts.snapshots`.
    pub snapshots: u64,
}

impl Review {
    fn waiting(&self, chat: &str, kind: Kind) -> bool {
        self.job.as_ref().is_some_and(|j| j.chat == chat && j.kind == kind) || self.queue.iter().any(|(c, k)| c == chat && *k == kind)
    }
}

/// What the spawn does about its "before" snapshot.
pub(super) enum Before {
    /// Taken just now: spawn.
    Ready,
    /// On its way: the spawn is called again on the wake that brings it.
    Wait,
    /// Cannot be taken: the start ends with this sentence.
    Failed(&'static str),
}

/// The snapshot before the spawn of `chat`. A folder whose file system reports no changes (a WSL
/// share opened from Windows) uses the last complete snapshot, as a message does (no walk of 22 to
/// 45 s in front of the start).
pub(super) fn before_for_spawn(wb: &mut Workbench, chat: &str) -> Before {
    if wb.agent.term.review.fresh.as_deref() == Some(chat) {
        wb.agent.term.review.fresh = None;
        return Before::Ready;
    }
    if wb.agent.term.review.waiting(chat, Kind::Before) {
        return Before::Wait;
    }
    let Some(root) = crate::agent::root(wb) else { return Before::Failed(NO_SNAPSHOT_TEXT) };
    if let Some(snap) = guard::ready_before_snapshot(wb) {
        install(wb, chat, root, snap);
        return Before::Ready;
    }
    wb.agent.term.review.queue.push_back((chat.to_string(), Kind::Before));
    pump(wb);
    if wb.agent.term.review.waiting(chat, Kind::Before) { Before::Wait } else { Before::Failed(NO_SNAPSHOT_TEXT) }
}

/// Is a "before" snapshot of `chat` on its way (the start must not be started a second time)?
pub(super) fn waiting_for_before(wb: &Workbench, chat: &str) -> bool {
    wb.agent.term.review.waiting(chat, Kind::Before)
}

fn install(wb: &mut Workbench, chat: &str, root: PathBuf, before: Snap) {
    let old = wb.agent.term.review.entries.insert(chat.to_string(), Entry { root, before, changes: None });
    free(old);
}

/// A snapshot is a whole folder's entries (tens of MB on a large folder): freed off the UI thread.
fn free(old: Option<Entry>) {
    if let Some(e) = old
        && e.before.local.is_some()
    {
        let _ = std::thread::Builder::new().name("ferrum-agent-free".into()).spawn(move || {
            drop(e);
            ferrum_platform::process::trim_heap();
        });
    }
}

/// The program of terminal chat `chat` was started (`termchat::spawn`, right after the process
/// began): what the last comparison said is gone.
pub fn started(wb: &mut Workbench, chat: &str) {
    if let Some(e) = wb.agent.term.review.entries.get_mut(chat) {
        e.changes = None;
    }
    wb.agent.chat_dirty = true;
}

/// The program of terminal chat `chat` ended: it exited, was stopped, or its session was lost.
/// The "after" snapshot and the comparison run on the snapshot thread.
pub fn ended(wb: &mut Workbench, chat: &str) {
    refresh(wb, chat);
}

/// Compare the folder with the chat's "before" snapshot now (the Refresh button, opening Review,
/// the end of the program): one snapshot on the thread; a request while one for the chat is
/// already waiting is dropped.
pub fn refresh(wb: &mut Workbench, chat: &str) {
    if !super::on(wb) {
        return;
    }
    let t = &mut wb.agent.term.review;
    if !t.entries.contains_key(chat) || t.waiting(chat, Kind::After) {
        return;
    }
    t.queue.push_back((chat.to_string(), Kind::After));
    pump(wb);
}

/// Start the next queued snapshot when none runs.
fn pump(wb: &mut Workbench) {
    while wb.agent.term.review.job.is_none() {
        let Some((chat, kind)) = wb.agent.term.review.queue.pop_front() else { return };
        let before = match kind {
            Kind::Before => None,
            Kind::After => match wb.agent.term.review.entries.get(&chat) {
                // the folder was switched since: nothing of this chat is compared in another folder
                Some(e) if Some(&e.root) == crate::agent::root(wb).as_ref() => Some(e.before.clone()),
                _ => {
                    wb.agent.term.review.entries.remove(&chat);
                    continue;
                }
            },
        };
        match guard::snapshot_for(wb, before) {
            Some(rx) => wb.agent.term.review.job = Some(Job { chat, kind, rx }),
            None => {
                if kind == Kind::Before {
                    super::fail(wb, &chat, NO_SNAPSHOT_TEXT);
                }
            }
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
    let Job { chat, kind, .. } = wb.agent.term.review.job.take().expect("job");
    match kind {
        Kind::Before => before_arrived(wb, cx, &chat, result),
        Kind::After => after_arrived(wb, &chat, result),
    }
    pump(wb);
    wb.agent.chat_dirty = true;
    true
}

fn before_arrived(wb: &mut Workbench, cx: &mut Cx, chat: &str, result: SnapResult) {
    // the start was withdrawn (a folder switch, Agents off, the chat deleted) while it waited:
    // nothing starts, nothing is kept
    let waits = wb.agent.term.chats.iter().any(|c| c.id == chat && matches!(c.state, super::State::Confirming | super::State::Gating));
    let root = crate::agent::root(wb);
    match result {
        Ok((snap, _)) => match root {
            Some(root) if waits => {
                wb.agent.term.review.snapshots += 1;
                install(wb, chat, root, snap);
                wb.agent.term.review.fresh = Some(chat.to_string());
                super::spawn(wb, cx, chat);
                // a spawn that did not ask for it leaves nothing behind
                wb.agent.term.review.fresh = None;
            }
            None if waits => super::fail(wb, chat, NO_SNAPSHOT_TEXT),
            _ => {}
        },
        Err(e) => {
            // (the reason is the remote host's or the thread's: no path, no content)
            log::warn!("terminal chat snapshot failed: {e}");
            if waits {
                super::fail(wb, chat, NO_SNAPSHOT_TEXT);
            }
        }
    }
}

fn after_arrived(wb: &mut Workbench, chat: &str, result: SnapResult) {
    match result {
        Ok((_, diff)) => {
            wb.agent.term.review.snapshots += 1;
            let Some(e) = wb.agent.term.review.entries.get_mut(chat) else { return };
            e.changes = diff.map(|(d, partial)| Changes {
                rows: d.into_iter().map(|d| Unannounced { path: d.path, change: d.change.as_str(), dangerous: d.dangerous, saved: None }).collect(),
                partial: partial || e.before.truncated,
                at_ms: ferrum_agent::util::now_ms() as i64,
            });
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
    wb.agent.term.review.entries.contains_key(chat)
}

/// Is a comparison of `chat` running or queued?
pub fn comparing(wb: &Workbench, chat: &str) -> bool {
    wb.agent.term.review.waiting(chat, Kind::After)
}

/// The count on the Review tab: the rows of the last comparison.
pub fn count(wb: &Workbench, chat: &str) -> usize {
    changes(wb, chat).map_or(0, |c| c.rows.len())
}

/// Chat `chat` is gone (deleted): its snapshot is dropped, a snapshot of it that is still on its
/// way is not used.
pub fn forget(wb: &mut Workbench, chat: &str) {
    let t = &mut wb.agent.term.review;
    let old = t.entries.remove(chat);
    t.queue.retain(|(c, _)| c != chat);
    if t.fresh.as_deref() == Some(chat) {
        t.fresh = None;
    }
    free(old);
}

/// Every chat is gone (a folder switch, the feature off, `agent::stop_all`). A snapshot still on
/// its way finishes and is dropped (its chat is not there).
pub fn forget_all(wb: &mut Workbench) {
    let t = &mut wb.agent.term.review;
    let old: Vec<Entry> = std::mem::take(&mut t.entries).into_values().collect();
    t.queue.clear();
    t.fresh = None;
    for e in old {
        free(Some(e));
    }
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
        "at": c.at_ms,
    })
}
