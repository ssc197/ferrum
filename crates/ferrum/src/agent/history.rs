//! Chat history in the window: "Show Chats..." (VS Code's chat
//! history Quick Pick), resuming a past chat, the chat reopened after a restart, rename /
//! delete / clear.
//!
//! * **Sources** (bounded, read-only, this folder only): Claude Code's own session store
//!   (`ferrum_agent::history::claude`, read on a background thread here, or by the Ferrum
//!   server inside a WSL distribution: `AgentHistory`, protocol 12); Codex's own threads
//!   (`thread/list` through the running Codex bridge, `_ferrum/history`; no model call);
//!   Ferrum's own index (`ferrum_agent::history::index`, an owner-only file in Ferrum's state
//!   folder, written on its own thread).
//! * **Resume.** Picking a past chat shows its transcript (from the agent's store, through
//!   the `reveal` sanitiser) as a chat that does not run; the next message opens it with
//!   ACP `session/resume` (Claude Code: `claude --resume <id>` with every launch limit and
//!   the configuration gate of any start; Codex: `thread/resume`). Review and attribution
//!   start with the resumed chat's next turn.
//! * **Restart.** The open chat of each folder is remembered in the index and shown again
//!   after a restart; nothing is started until the next message.
//! * **Energy.** Nothing runs until the chat is shown or a history command is used: one
//!   short thread per read, the index writer blocks on its queue when idle. No timer.

use std::path::{Path, PathBuf};

use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_agent::history::{self as h, Listing, Summary, Transcript, index::Index};
use ferrum_agent::runtime::{Purpose, SessionState};
use ferrum_gfx::Cx;
use serde_json::{Value, json};

use crate::notify::Level;
use crate::quick_input::QuickItem;
use crate::workbench::Workbench;

/// A restored transcript keeps at most this many bytes (the newest).
const RESTORED_MAX_BYTES: usize = 4 << 20;

/// A past chat shown in the chat view that does not run yet.
pub struct Restored {
    pub agent: String,
    pub id: String,
    pub title: String,
    pub state: SessionState,
    /// Codex chats whose transcript can only be read once Codex runs: read before the
    /// resume (`true` until then).
    pub deferred: bool,
}

/// Answers from background reads.
enum Msg {
    ClaudeList { generation: u64, result: Result<Listing, String> },
    Transcript { key: Option<String>, pick: Summary, reopen: bool, result: Result<Transcript, String> },
    Trashed { id: String, result: Result<(), String> },
}

/// What a pick is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose2 {
    Open,
    Rename,
    Delete,
    /// The History tab of the IDE chat (`history_tab.rs`): no pick opens; the listings go to
    /// the tab when both stores have answered.
    Tab,
}

/// A listing being gathered: Claude Code's store and Codex's threads.
struct Gather {
    generation: u64,
    purpose: Purpose2,
    /// Codex's own store was asked (it runs); else its listing is Ferrum's entries only (a filter of Codex is not forgotten on a list its store did not answer).
    codex_asked: bool,
    claude: Option<Listing>,
    codex: Option<Listing>,
}

/// An extension request of ours on the Codex connection.
#[derive(Clone, Debug)]
enum Ext {
    List { generation: u64 },
    Read { pick: Summary, reopen: bool, resume: bool },
    Delete { id: String },
}

pub struct History {
    index: Option<Index>,
    pub restored: Option<Restored>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    writer: Option<Sender<(PathBuf, String)>>,
    /// Told when the writer thread ends (it drained its queue): the quit waits for it within its
    /// bound ([`quit_flush`], a terminal chat's title written on quit reaches the disk).
    writer_done: Option<Receiver<()>>,
    gather: Option<Gather>,
    generation: u64,
    ext: Vec<(String, i64, Ext)>,
    /// The folder whose open chat was looked for after the start (once per folder).
    reopen_checked: Option<String>,
    zone: Option<ferrum_agent::routines::Zone>,
    /// What the last pick listed (dump / tests): (group, label, description, id).
    pub last_pick: Vec<(String, String, String, String)>,
    pub last_notes: Vec<String>,
    pub picks_opened: u64,
    /// The rows of the open pick (its items name them by index into this) and the listing
    /// it belongs to (its items are completed when the stores answer).
    pick_rows: Vec<Summary>,
    pick_live: Option<u64>,
    pub reads: u64,
    pub resumed: u64,
    /// Writes of the index handed to the writer thread (dump `/agent/history/writes`; a terminal chat's title is written on its exit, not on every change).
    pub writes: u64,
    /// Files handed to the writer thread, and those it has written (or failed to):
    /// equal when nothing waits in its queue (dump `/agent/history/writerIdle`, for tests).
    handed: u64,
    flushed: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Bumped on every change of the index (Agent Mode's chat list rebuilds on a change).
    pub version: u64,
    /// The IDE chat's History tab while it is open (`history_tab.rs`).
    pub tab: Option<super::history_tab::Tab>,
    /// The index file's modification time when it was read, and after this window's last
    /// write (written by the writer thread): another window's write differs from both.
    loaded_mtime: Option<std::time::SystemTime>,
    written_mtime: std::sync::Arc<std::sync::Mutex<Option<std::time::SystemTime>>>,
}

impl Default for History {
    fn default() -> Self {
        let (tx, rx) = unbounded();
        History {
            index: None,
            restored: None,
            tx,
            rx,
            writer: None,
            writer_done: None,
            gather: None,
            generation: 0,
            ext: Vec::new(),
            reopen_checked: None,
            zone: None,
            last_pick: Vec::new(),
            last_notes: Vec::new(),
            picks_opened: 0,
            pick_rows: Vec::new(),
            pick_live: None,
            reads: 0,
            resumed: 0,
            writes: 0,
            handed: 0,
            flushed: Default::default(),
            version: 0,
            tab: None,
            loaded_mtime: None,
            written_mtime: Default::default(),
        }
    }
}

// ---------------------------------------------------------------- folder, index

/// (index key, the folder on the agent's host): a local folder by its path, a remote one
/// prefixed with the host (`WSL: Ubuntu:/home/u/p`).
pub(crate) fn folder(wb: &Workbench) -> Option<(String, String)> {
    let root = super::root(wb)?;
    let path = root.to_string_lossy().into_owned();
    let key = if super::hostfs::folder_is_remote(wb) { format!("{}:{path}", wb.host.label()) } else { path.clone() };
    Some((key, path))
}

fn index_path() -> PathBuf {
    crate::journal::state_dir().join("chat-history.json")
}

pub(crate) fn index(wb: &mut Workbench) -> &mut Index {
    let hs = &mut wb.agent.history;
    if hs.index.is_none() {
        hs.loaded_mtime = std::fs::metadata(index_path()).and_then(|m| m.modified()).ok();
        hs.version += 1;
    }
    hs.index.get_or_insert_with(|| Index::load(&index_path()))
}

/// The window gained the focus: another window may have written the index (its
/// modification time is compared first; no watcher, no timer). Returns: re-read.
pub fn reload_if_changed(wb: &mut Workbench) -> bool {
    let hs = &mut wb.agent.history;
    if hs.index.is_none() {
        return false;
    }
    let Ok(m) = std::fs::metadata(index_path()).and_then(|m| m.modified()) else { return false };
    let written = hs.written_mtime.lock().ok().and_then(|w| *w);
    if Some(m) == hs.loaded_mtime || Some(m) == written {
        return false;
    }
    hs.index = Some(Index::load(&index_path()));
    hs.loaded_mtime = Some(m);
    hs.version += 1;
    true
}

/// Every agent of a chat in Ferrum's history (any folder): the agents a user from before the
/// added-agents list keeps (`added::migrate_once`).
pub fn agents_used(wb: &mut Workbench) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in &index(wb).entries {
        if !out.contains(&e.agent) {
            out.push(e.agent.clone());
        }
    }
    out
}

/// The switch of Agents is about to turn off (called BEFORE the switch changes: afterwards `save` is
/// refused): hand the writer thread its last write and let it end. The thread drains what is queued
/// and exits when the sender is gone; none is left behind.
pub fn flush_and_stop(wb: &mut Workbench) {
    if wb.agent.history.writer.is_some() {
        save(wb);
    }
    wb.agent.history.writer = None;
}

/// Write the index on the writer thread (blocked on its queue when idle).
pub(crate) fn save(wb: &mut Workbench) {
    // NOTE: with Agents off this returns before it bumps the history version, so a pending history write
    // is not flushed. The live switch flushes the history BEFORE Agents is stopped ([`flush_and_stop`]).
    if crate::features::refused(wb, crate::features::Feature::Agents, "save") {
        return;
    }
    let Some(ix) = wb.agent.history.index.as_ref() else { return };
    let text = ix.to_json().to_string();
    wb.agent.history.version += 1;
    wb.agent.history.writes += 1;
    write_on_writer(wb, index_path(), text);
}

/// Quit: the writer thread gets no more work and ends once it has written what is queued (a
/// terminal chat's title persisted by the quit among it). The receiver is told when it ended;
/// the quit waits for it within its bound. `None`: no writer runs.
pub fn quit_flush(wb: &mut Workbench) -> Option<Receiver<()>> {
    wb.agent.history.writer = None;
    wb.agent.history.writer_done.take()
}

/// Write `text` to `path` (owner-only, a new file and a rename) on the history writer thread,
/// which blocks on its queue when idle. Of several writes queued for one file only the newest
/// is written. (Also the terminal agents' approval store.)
pub(crate) fn write_on_writer(wb: &mut Workbench, path: PathBuf, text: String) {
    #[cfg(debug_assertions)]
    let slow = slow_writer_for_tests(wb);
    let hs = &mut wb.agent.history;
    if hs.writer.is_none() {
        let (tx, rx) = unbounded::<(PathBuf, String)>();
        let (done_tx, done_rx) = unbounded::<()>();
        let written = hs.written_mtime.clone();
        let flushed = hs.flushed.clone();
        let index = index_path();
        let spawned = std::thread::Builder::new().name("ferrum-agent-history".into()).spawn(move || {
            // told when the queue is drained and closed (the quit waits for it: `quit_flush`)
            let _done = DoneOnDrop(done_tx);
            while let Ok(first) = rx.recv() {
                // a slow disk, in a debug build's scripted test only (the quit's wait is pinned)
                #[cfg(debug_assertions)]
                if slow {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                // only the newest of what is queued, per file
                let mut newest: Vec<(PathBuf, String)> = vec![first];
                let mut taken = 1u64;
                for (p, t) in rx.try_iter() {
                    taken += 1;
                    match newest.iter_mut().find(|(q, _)| *q == p) {
                        Some(slot) => slot.1 = t,
                        None => newest.push((p, t)),
                    }
                }
                for (p, t) in newest {
                    if let Some(d) = p.parent() {
                        let _ = ferrum_platform::private::ensure_private_dir(d);
                    }
                    if let Err(e) = ferrum_agent::routines::store::write_private(&p, &t) {
                        log::warn!("chat history: {} could not be written: {e}", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                    }
                    if p == index
                        && let (Ok(m), Ok(mut w)) = (std::fs::metadata(&p).and_then(|m| m.modified()), written.lock())
                    {
                        *w = Some(m);
                    }
                }
                flushed.fetch_add(taken, std::sync::atomic::Ordering::Release);
            }
        });
        if spawned.is_err() {
            return;
        }
        hs.writer = Some(tx);
        hs.writer_done = Some(done_rx);
    }
    if let Some(w) = &hs.writer
        && w.send((path, text)).is_ok()
    {
        hs.handed += 1;
    }
}

/// Test only: `FERRUM_TEST_HISTORY_SLOW_WRITER=1` in a debug
/// build's scripted run makes the history writer wait 200 ms before each write (a slow disk), so
/// a test sees whether the quit waits for it. Read once; compiled in debug builds only (a release
/// binary holds neither the name nor the wait).
#[cfg(debug_assertions)]
fn slow_writer_for_tests(wb: &Workbench) -> bool {
    static SLOW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    wb.commands.test_mode && *SLOW.get_or_init(|| std::env::var_os("FERRUM_TEST_HISTORY_SLOW_WRITER").is_some_and(|v| v == "1"))
}

/// Sends once when dropped: the writer thread's end, also when it panicked.
struct DoneOnDrop(Sender<()>);

impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

fn now_ms() -> i64 {
    ferrum_agent::util::now_ms() as i64
}

/// The restored chat of `agent`, if one is shown.
pub fn restored_for<'a>(wb: &'a Workbench, agent: &str) -> Option<&'a Restored> {
    wb.agent.history.restored.as_ref().filter(|r| r.agent == agent)
}

// ---------------------------------------------------------------- the stores

fn trash_local(p: &Path) -> Result<(), String> {
    let base = p.parent().map(Path::to_path_buf).unwrap_or_default();
    ferrum_workspace::fsops::apply(&ferrum_workspace::fsops::ResourceOp::Delete { path: p.to_path_buf(), recursive: false, ignore_if_not_exists: false }, &[base]).map(|_| ())
}

/// Run a request on Claude Code's store of this folder on a background thread: on this
/// machine, or on the remote host through its Ferrum server. `done` turns the answer into
/// a message for the UI.
fn claude_request(wb: &mut Workbench, req: Value, done: impl FnOnce(Value) -> Msg + Send + 'static) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "claude_request") {
        return;
    }
    let tx = wb.agent.history.tx.clone();
    let waker = wb.waker.clone();
    let Some((_, path)) = folder(wb) else { return };
    // the folder as opened, when its links make it another path (a terminal there may have
    // recorded that spelling)
    let opened = super::hostfs::root_display(wb).map(|p| p.to_string_lossy().into_owned()).filter(|p| *p != path);
    let trusted = wb.agents_trusted();
    let remote = if super::hostfs::folder_is_remote(wb) {
        if !wb.host.conn().is_some_and(|c| c.server_has(ferrum_remote::version::CAP_AGENT_HISTORY)) {
            let _ = tx.send(done(json!({"ok": false, "error": "The Ferrum server on the remote host is too old to list Claude Code's chats: reconnect to update it."})));
            waker();
            return;
        }
        match super::ensure_remote(wb) {
            Some(r) => Some(r),
            None => {
                let _ = tx.send(done(json!({"ok": false, "error": "the remote host's agent service is not available"})));
                waker();
                return;
            }
        }
    } else {
        None
    };
    wb.agent.history.reads += 1;
    let r = std::thread::Builder::new().name("ferrum-agent-history-read".into()).spawn(move || {
        let answer = match remote {
            Some(r) => r.host.history(&req.to_string()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_else(|| json!({"ok": false, "error": "the remote host did not answer"})),
            None => {
                let also = wsl_store(&path).or_else(|| opened.as_deref().and_then(wsl_store));
                let env = h::ops::Env { folder: path, aliases: opened.into_iter().collect(), claude_dir: ferrum_agent::customize::Homes::from_env().map(|h| h.claude_dir), also, trusted, trash: &trash_local };
                h::ops::serve(&env, &req)
            }
        };
        let _ = tx.send(done(answer));
        waker();
    });
    if let Err(e) = r {
        log::warn!("chat history: no thread: {e}");
    }
}

/// A folder inside a WSL distribution opened as a Windows share (`\\wsl.localhost\Ubuntu\
/// home\u\proj`): Claude Code run in that distribution's terminal keeps its sessions under the
/// Linux path (`/home/u/proj`) in the distribution user's store, reached through the same share
/// (`\\wsl.localhost\Ubuntu\home\u\.claude`). The user is the one whose home holds the
/// folder (`/home/<user>/...`, `/root/...`); a folder elsewhere has no store known here.
fn wsl_store(folder: &str) -> Option<h::claude::Place> {
    let (distro, linux) = crate::host::launch::wsl_location(folder)?;
    let l = std::str::from_utf8(linux.as_bytes()).ok()?.to_string();
    let mut parts = l.split('/').filter(|c| !c.is_empty());
    let home = match (parts.next()?, parts.next()) {
        ("home", Some(user)) if user != "." && user != ".." => format!("/home/{user}"),
        ("root", _) => "/root".to_string(),
        _ => return None,
    };
    let dir = ferrum_remote::path::wsl_to_windows(&ferrum_remote::RemotePath::parse(&format!("{home}/.claude")).ok()?, &distro, "/mnt/")?;
    Some(h::claude::Place { claude_dir: PathBuf::from(dir), folders: vec![l] })
}

/// The Codex connection, when it runs and is ready.
fn codex_ready(wb: &Workbench) -> bool {
    wb.agent.conns.get(h::CODEX).is_some_and(|c| c.ready && c.exited.is_none() && c.rt.as_ref().and_then(|rt| rt.init()).is_some())
}

fn codex_request(wb: &mut Workbench, params: Value, what: Ext) -> bool {
    let Some(req) = super::with_rt(wb, h::CODEX, |rt, _| rt.ext_request(ferrum_agent::bridge::HISTORY_METHOD, params)) else { return false };
    wb.agent.history.ext.push((h::CODEX.to_string(), req.0, what));
    true
}

// ---------------------------------------------------------------- Show Chats...

/// "Show Chats...": gather the folder's past chats, then open the pick.
pub fn show(wb: &mut Workbench, cx: &mut Cx) {
    start_pick(wb, cx, Purpose2::Open);
}

/// The History tab asks for the folder's chats (no pick opens).
pub(crate) fn start_tab(wb: &mut Workbench, cx: &mut Cx) {
    start_pick(wb, cx, Purpose2::Tab);
}

fn start_pick(wb: &mut Workbench, _cx: &mut Cx, purpose: Purpose2) {
    if let Some(why) = super::unavailable_reason(wb) {
        if purpose != Purpose2::Tab {
            wb.notify(Level::Info, &why);
        }
        return;
    }
    wb.agent.history.generation += 1;
    let generation = wb.agent.history.generation;
    let codex = if codex_ready(wb) && codex_request(wb, json!({"op": "list", "cwd": folder(wb).map(|f| f.1).unwrap_or_default()}), Ext::List { generation }) {
        None
    } else {
        // Codex is not running: Ferrum's own entries of its chats are listed
        Some(Listing::default())
    };
    wb.agent.history.gather = Some(Gather { generation, purpose, codex_asked: codex.is_none(), claude: None, codex });
    // the pick opens at once with Ferrum's own entries (this window's chats included) and
    // is completed when the agents' stores answer
    if purpose != Purpose2::Tab
        && let Some((key, _)) = folder(wb)
    {
        let first = index(wb).merge(&key, &[]);
        open_list(wb, purpose, first, Vec::new(), generation, false);
    }
    claude_request(wb, json!({"op": "list"}), move |v| Msg::ClaudeList {
        generation,
        result: match h::ops::error_of(&v) {
            None => Ok(Listing::from_json(&v)),
            Some(e) => Err(e),
        },
    });
}

/// The pick opens when both listings are in.
fn gather_done(wb: &mut Workbench) {
    let Some(g) = &wb.agent.history.gather else { return };
    if g.claude.is_none() || g.codex.is_none() {
        return;
    }
    let Some(g) = wb.agent.history.gather.take() else { return };
    let Some((key, _)) = folder(wb) else { return };
    let sources = [g.claude.unwrap_or_default(), g.codex.unwrap_or_default()];
    if g.purpose == Purpose2::Tab {
        // each store answered in full: it was asked, and its listing has no note (an error is one)
        let answered = [sources[0].notes.is_empty(), g.codex_asked && sources[1].notes.is_empty()];
        if let Some(t) = wb.agent.history.tab.as_mut() {
            t.set_sources(sources.into(), answered);
        }
        return;
    }
    let mut notes: Vec<String> = sources.iter().flat_map(|l| l.notes.clone()).collect();
    if !codex_ready(wb) && matches!(wb.agent.avail.get(h::CODEX), Some(super::Avail::Ready { .. })) {
        notes.push("Codex is not running: only its chats started in Ferrum are listed.".into());
    }
    let all = index(wb).merge(&key, &sources);
    open_list(wb, g.purpose, all, notes, g.generation, true);
}

/// "Now" for the day grouping of chats (Today / Yesterday / ...): the wall clock, or in
/// tests the fixed instant `FERRUM_TEST_NOW_MS` names (read once), so a run that crosses
/// midnight groups the same way.
pub(crate) fn grouping_now_ms() -> i64 {
    static FIXED: std::sync::OnceLock<Option<i64>> = std::sync::OnceLock::new();
    FIXED.get_or_init(|| std::env::var("FERRUM_TEST_NOW_MS").ok().and_then(|v| v.trim().parse().ok())).unwrap_or_else(now_ms)
}

/// Today / Yesterday / Last 7 days / Older (local time), and the time to show.
pub(crate) fn when(wb: &mut Workbench, ms: i64) -> (&'static str, String) {
    let zone = wb.agent.history.zone.get_or_insert_with(ferrum_agent::routines::Zone::local);
    day_group(zone, grouping_now_ms(), ms)
}

/// The time [`when`] shows for `ms`, for a caller with only a shared borrow (a tooltip, a dump):
/// empty while the zone is not known yet (a list sets it when it is built).
pub(crate) fn when_text(wb: &Workbench, ms: i64) -> String {
    wb.agent.history.zone.as_ref().map(|z| day_group(z, grouping_now_ms(), ms).1).unwrap_or_default()
}

/// The day group of `ms` seen at `now` (both ms since the epoch) in `zone`: calendar days
/// in local time, not 24-hour spans (a chat at 23:59 is "Yesterday" at 00:01).
fn day_group(zone: &ferrum_agent::routines::Zone, now: i64, ms: i64) -> (&'static str, String) {
    if ms <= 0 {
        return ("Older", String::new());
    }
    let now = zone.to_local(now.div_euclid(1000));
    let t = zone.to_local(ms.div_euclid(1000));
    let days = now.days() - t.days();
    let hm = format!("{:02}:{:02}", t.hh, t.mm);
    match days {
        i64::MIN..=0 => ("Today", hm),
        1 => ("Yesterday", format!("Yesterday {hm}")),
        2..=6 => ("Last 7 days", t.short()),
        _ => ("Older", t.long()),
    }
}

/// "Filter History by Agent..." (the palette's route: the Quick Pick; the History tab's button opens
/// an anchored dropdown at itself instead).
pub fn filter_by_agent(wb: &mut Workbench, _cx: &mut Cx) {
    if let Some(why) = super::unavailable_reason(wb) {
        wb.notify(Level::Info, &why);
        return;
    }
    super::history_tab::filter_pick(wb);
}

/// Is the chat index loaded (else a stored agent name is not known yet)?
pub(crate) fn index_loaded(wb: &Workbench) -> bool {
    wb.agent.history.index.is_some()
}

/// The newest name the chat index stored with a chat of `agent` (untrusted text: a mark reveals it).
pub(crate) fn stored_agent_name(wb: &Workbench, agent: &str) -> Option<String> {
    wb.agent.history.index.as_ref().and_then(|ix| ix.entries.iter().filter(|e| e.agent == agent && e.agent_name.is_some()).max_by_key(|e| e.updated_ms)).and_then(|e| e.agent_name.clone())
}

pub(crate) fn agent_name(wb: &Workbench, agent: &str) -> String {
    match agent {
        h::CLAUDE => "Claude Code".into(),
        h::CODEX => "Codex".into(),
        // a terminal agent: "<name> (terminal agent)", the configured name, else the
        // newest name stored with its chats (revealed), else its id
        a if super::termchat::is_terminal(a) => match super::termchat::agent(wb, a) {
            Some(def) => def.printed(),
            None => {
                let stored = wb.agent.history.index.as_ref().and_then(|ix| ix.entries.iter().filter(|e| e.agent == a && e.agent_name.is_some()).max_by_key(|e| e.updated_ms)).and_then(|e| e.agent_name.clone());
                super::termchat::printed_name(wb, a, stored.as_deref())
            }
        },
        // a configured agent by its entry; a removed one (no entry) by the
        // name its chats stored, else its id, revealed, " (custom)" when it reads as a built-in's
        a if wb.agent.entry(a).is_some() => wb.agent.display_name(a),
        a => crate::mark::label(&crate::agent_mode::nav::mark_in(&crate::agent_mode::nav::configured_agents(wb), a, stored_agent_name(wb, a).as_deref())),
    }
}

/// "5 Dec 2026, 14:32": a time in local time, for a terminal chat's default title and its past
/// page; empty for no time.
pub(crate) fn local_time_text(wb: &mut Workbench, ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let zone = wb.agent.history.zone.get_or_insert_with(ferrum_agent::routines::Zone::local);
    let t = zone.to_local(ms.div_euclid(1000));
    let month = ferrum_agent::routines::tz::MONTH_NAMES[(t.m.clamp(1, 12) - 1) as usize];
    format!("{} {month} {}, {:02}:{:02}", t.d, t.y, t.hh, t.mm)
}

/// The current chat of this window (agent, session): the live one or the restored one.
pub(crate) fn current(wb: &Workbench) -> Option<(String, String)> {
    // a terminal chat whose body is on screen is the current chat
    if let Some(ids) = super::termchat::shown_ids(wb) {
        return Some(ids);
    }
    let sel = wb.agent.selected.clone();
    if let Some(sid) = wb.agent.conns.get(&sel).and_then(|c| c.session.clone()) {
        return Some((sel, sid));
    }
    wb.agent.history.restored.as_ref().map(|r| (r.agent.clone(), r.id.clone()))
}

fn pick_title(purpose: Purpose2) -> &'static str {
    match purpose {
        Purpose2::Open => "Select a chat",
        Purpose2::Rename => "Select a chat to rename",
        Purpose2::Delete => "Select a chat to delete from the history",
        Purpose2::Tab => "Select a chat",
    }
}

/// Open the pick, or complete the one open for this listing (`complete`: every source
/// answered).
fn open_list(wb: &mut Workbench, purpose: Purpose2, all: Vec<Summary>, notes: Vec<String>, generation: u64, complete: bool) {
    let cur = current(wb);
    let mut items = Vec::new();
    let mut last_group = "";
    let mut shown = Vec::new();
    let configured = crate::agent_mode::nav::configured_agents(wb);
    for s in all.iter() {
        let (group, time) = when(wb, s.updated_ms);
        // the agent as its mark names it: a terminal agent's says "(terminal)", a stored
        // name is revealed
        let mut desc = vec![crate::mark::label(&crate::agent_mode::nav::mark_in(&configured, &s.agent, s.agent_name.as_deref()))];
        if !time.is_empty() {
            desc.push(time);
        }
        if let Some(n) = s.messages.filter(|n| *n > 0) {
            desc.push(format!("{n} message{}", if n == 1 { "" } else { "s" }));
        }
        if cur.as_ref().is_some_and(|(a, i)| *a == s.agent && *i == s.id) {
            desc.push("current".into());
        }
        // a chat of this window that was handed off: it opens read-only (`handoff.rs`)
        if let Some(h) = super::handoff::handed_off(wb, &s.agent, &s.id) {
            desc.push(format!("handed off at {}", h.at));
        }
        let label = ferrum_agent::policy::reveal(if s.title.is_empty() { "(untitled chat)" } else { &s.title });
        let description = desc.join(" \u{00b7} ");
        let first = group != last_group;
        last_group = group;
        shown.push((group.to_string(), label.clone(), description.clone(), format!("{}\n{}", s.agent, s.id)));
        items.push(QuickItem { label, description, id: format!("{}\n{}", s.agent, s.id), group: first.then(|| group.to_string()), ..Default::default() });
    }
    let title = pick_title(purpose);
    let ours_open = wb.agent.history.pick_live == Some(generation) && wb.quick.as_ref().is_some_and(|q| q.input.placeholder == title && q.mode.name() == "pick");
    let hs = &mut wb.agent.history;
    hs.last_pick = shown;
    hs.last_notes = notes.clone();
    if ours_open {
        // completed in place: what the user typed and the filter stay
        hs.pick_rows = all;
        if let Some(q) = wb.quick.as_mut() {
            if let crate::quick_input::QuickMode::Pick { items: it, .. } = &mut q.mode {
                *it = items;
            }
            q.message = notes.join(" ");
            q.computed_for = None;
        }
        crate::quick_input::refresh(wb);
        return;
    }
    if hs.pick_live == Some(generation) && complete {
        // the user closed the pick meanwhile
        return;
    }
    if items.is_empty() {
        if complete {
            let msg = if notes.is_empty() { "No chats in this folder yet.".to_string() } else { format!("No chats listed. {}", notes.join(" ")) };
            wb.notify(Level::Info, &msg);
        }
        return;
    }
    hs.picks_opened += 1;
    hs.pick_live = Some(generation);
    hs.pick_rows = all;
    crate::quick_input::open_pick(wb, title, items, move |wb, cx, it| {
        let Some(s) = wb.agent.history.pick_rows.iter().find(|s| format!("{}\n{}", s.agent, s.id) == it.id).cloned() else { return };
        match purpose {
            Purpose2::Open => open_past(wb, cx, s),
            Purpose2::Rename => rename(wb, s),
            Purpose2::Delete => delete(wb, s),
            Purpose2::Tab => {}
        }
    });
    // what was not listed: one line under the input (the placeholder stays VS Code's)
    if !notes.is_empty()
        && let Some(q) = wb.quick.as_mut()
    {
        q.message = notes.join(" ");
    }
}

// ---------------------------------------------------------------- opening a past chat

/// Show past chat `s` (its transcript from the agent's store); it resumes with the next
/// message. A chat of this window that still runs is simply shown again.
pub(crate) fn open_past(wb: &mut Workbench, cx: &mut Cx, s: Summary) {
    // another chat is the body now; a terminal chat's program keeps running, hidden
    super::termchat::unshow(wb);
    // a terminal chat: shown again when it is this window's, else its past page;
    // nothing is started
    if super::termchat::is_terminal(&s.agent) {
        super::termchat::open_past(wb, cx, &s);
        return;
    }
    if wb.agent.entry(&s.agent).is_none() {
        wb.notify(Level::Warning, &format!("{} is not an agent of this Ferrum.", s.agent));
        return;
    }
    if current(wb).is_some_and(|(a, i)| a == s.agent && i == s.id) {
        super::open_chat(wb, cx);
        return;
    }
    // a chat of this window whose session the agent still has: show it
    let live = wb.agent.conns.get(&s.agent).and_then(|c| c.rt.as_ref()).is_some_and(|rt| rt.session(&s.id).is_some());
    if live {
        detach_current(wb);
        wb.agent.selected = s.agent.clone();
        // another agent was on screen: the chat this one replaces on its own connection goes
        // to the list and ends for the vault hub, as `detach_current` does
        let replaced = wb.agent.conns.get_mut(&s.agent).and_then(|c| c.session.take()).filter(|x| *x != s.id);
        if let Some(old) = replaced {
            crate::vault::hub::end_session(wb, &s.agent, &old);
            if let Some(c) = wb.agent.conns.get_mut(&s.agent)
                && !c.history.contains(&old)
            {
                c.history.push(old);
            }
        }
        if let Some(c) = wb.agent.conns.get_mut(&s.agent) {
            c.history.retain(|x| *x != s.id);
            c.session = Some(s.id.clone());
        }
        // shown again: its calls are served
        crate::vault::hub::chat_shown(wb, &s.agent, &s.id);
        if let Some((key, _)) = folder(wb) {
            note_shown(wb, &key, &s.agent, &s.id);
            save(wb);
        }
        super::open_chat(wb, cx);
        wb.agent.chat_dirty = true;
        return;
    }
    load(wb, s, false);
    super::open_chat(wb, cx);
}

/// The chat on screen goes to this window's list (New Chat does the same).
fn detach_current(wb: &mut Workbench) {
    let sel = wb.agent.selected.clone();
    let old = wb.agent.conns.get_mut(&sel).and_then(|c| c.session.take());
    if let Some(s) = old {
        // the chat leaves the Chat tab: it ends for the vault hub
        crate::vault::hub::end_session(wb, &sel, &s);
        if let Some(c) = wb.agent.conns.get_mut(&sel)
            && !c.history.contains(&s)
        {
            c.history.push(s);
        }
    }
    wb.agent.history.restored = None;
    wb.agent.catchup = None;
    wb.agent.review.selected_turn = None;
}

/// Read the transcript of `s` (Claude Code: its store; Codex: `thread/read` when Codex
/// runs, else deferred to the resume).
fn load(wb: &mut Workbench, s: Summary, reopen: bool) {
    match s.agent.as_str() {
        h::CLAUDE => {
            let pick = s.clone();
            let key = folder(wb).map(|f| f.0);
            claude_request(wb, json!({"op": "read", "id": s.id}), move |v| Msg::Transcript {
                key,
                pick,
                reopen,
                result: match h::ops::error_of(&v) {
                    None => Ok(Transcript::from_json(&v)),
                    Some(e) => Err(e),
                },
            });
        }
        h::CODEX if codex_ready(wb) => {
            let cwd = folder(wb).map(|f| f.1).unwrap_or_default();
            if !codex_request(wb, json!({"op": "read", "sessionId": s.id, "cwd": cwd}), Ext::Read { pick: s.clone(), reopen, resume: false }) {
                show_restored(wb, s, Transcript::default(), true, reopen);
            }
        }
        h::CODEX => show_restored(wb, s, Transcript::default(), true, reopen),
        _ => wb.notify(Level::Info, "Only Claude Code and Codex chats can be continued from the history."),
    }
}

fn show_restored(wb: &mut Workbench, s: Summary, t: Transcript, deferred: bool, reopen: bool) {
    // a reopen never replaces what the user has since started or opened
    if reopen && (wb.agent.history.restored.is_some() || wb.agent.conns.get(&s.agent).is_some_and(|c| c.session.is_some())) {
        return;
    }
    let Some(root) = super::root(wb) else { return };
    detach_current(wb);
    let title = t.title.clone().filter(|_| s.title.is_empty()).unwrap_or_else(|| s.title.clone());
    let state = SessionState::restored(&s.id, &root, Some(&title), &t.items, RESTORED_MAX_BYTES);
    wb.agent.selected = s.agent.clone();
    wb.agent.history.restored = Some(Restored { agent: s.agent.clone(), id: s.id.clone(), title: title.clone(), state, deferred });
    let mut notes = t.notes.clone();
    let name = agent_name(wb, &s.agent);
    if deferred {
        notes.push(format!("This {name} chat ({}) continues with your next message; its earlier messages are shown once {name} has started.", quoted_title(&title)));
    } else {
        notes.push(format!("Past {name} chat. Your next message continues it (review and attribution start with that turn)."));
    }
    let key = super::extras_key(&s.agent, &format!("~{}", s.agent));
    wb.agent.extras.remove(&key);
    for n in notes {
        super::push_extra(wb, &s.agent, super::Extra::Notice(n));
    }
    if let Some((k, _)) = folder(wb) {
        note_shown(wb, &k, &s.agent, &s.id);
        save(wb);
    }
    wb.agent.chat_dirty = true;
}

/// The window leaves its folder (another folder, another host, none): the past chat on screen
/// belongs to that folder and goes with it, and the next folder's own open chat is looked for.
/// Not part of `agent::stop_all`, which also runs when the folder stays (trust, availability).
pub fn folder_left(wb: &mut Workbench) {
    wb.agent.history.restored = None;
    wb.agent.history.reopen_checked = None;
}

/// The window's folder was opened to show a chat the user picked: its own open chat is not
/// looked for (Agent Mode's chat list).
pub fn skip_reopen(wb: &mut Workbench) {
    wb.agent.history.reopen_checked = wb.workspace.as_ref().map(|w| format!("{:?}", w.root));
}

/// The chat each folder had open is shown again after a restart (once per folder; nothing
/// is started).
pub fn maybe_reopen(wb: &mut Workbench) {
    // called on paints of the empty chat: the cheap checks first (no file system access)
    let Some(raw) = wb.workspace.as_ref().map(|w| format!("{:?}", w.root)) else { return };
    if wb.agent.history.reopen_checked.as_deref() == Some(raw.as_str()) || super::unavailable(wb).is_some() {
        return;
    }
    wb.agent.history.reopen_checked = Some(raw);
    let Some((key, _)) = folder(wb) else { return };
    let Some((agent, id)) = index(wb).open.get(&key).cloned() else { return };
    // a terminal chat is shown as its past page (an `Ended` chat): nothing is started
    if super::termchat::is_terminal(&agent) {
        super::termchat::reopen(wb, &agent, &id);
        return;
    }
    // only Claude Code and Codex keep a history to continue from: another agent's chat is not
    // reopened (and does not raise a notice on every start)
    if !matches!(agent.as_str(), h::CLAUDE | h::CODEX) || wb.agent.entry(&agent).is_none() || wb.agent.conns.get(&agent).is_some_and(|c| c.session.is_some()) {
        return;
    }
    let s = index(wb).merge(&key, &[]).into_iter().find(|s| s.agent == agent && s.id == id).unwrap_or(Summary { agent, id, ..Default::default() });
    load(wb, s, true);
}

/// The folder's open chat is a terminal chat: it is shown as its past page (an `Ended`
/// chat) before the welcome is painted, and nothing is started. Called on paints of the chat view
/// with no chat shown; another agent's open chat is left to [`maybe_reopen`].
pub fn maybe_reopen_terminal(wb: &mut Workbench) {
    let Some(raw) = wb.workspace.as_ref().map(|w| format!("{:?}", w.root)) else { return };
    if wb.agent.history.reopen_checked.as_deref() == Some(raw.as_str()) || super::unavailable(wb).is_some() {
        return;
    }
    let Some((key, _)) = folder(wb) else { return };
    let Some((agent, id)) = index(wb).open.get(&key).cloned() else { return };
    if !super::termchat::is_terminal(&agent) {
        return;
    }
    wb.agent.history.reopen_checked = Some(raw);
    super::termchat::reopen(wb, &agent, &id);
}

/// The session layer asks for a chat session: a shown past chat of `id` is resumed.
pub fn open_session(wb: &mut Workbench, id: &str, root: &Path, purpose: Purpose) -> Result<(), String> {
    // a remote window's chat waits for its server's relay to answer: its
    // address must name the port the server reported (`vault::endpoint::settle` asks again)
    if crate::vault::endpoint::relay_wait(wb, id, purpose) {
        return Ok(());
    }
    let restored = wb.agent.history.restored.as_ref().filter(|r| r.agent == id && purpose == Purpose::Chat);
    let Some(r) = restored else {
        // a chat session of Claude Code gets the Vault address when the local door is open
        // (`vault::endpoint`); never an inline one
        let extras = if purpose == Purpose::Chat { crate::vault::endpoint::extras_for(wb, id) } else { None };
        let x = extras.as_ref().map(|e| e.id);
        let r = super::with_rt(wb, id, |rt, _| rt.new_session_with(root, purpose, extras).map(|_| ())).unwrap_or_else(|| Err("the agent is not running".into()));
        if r.is_err() {
            crate::vault::endpoint::not_sent(wb, id, x);
        }
        return r;
    };
    if r.deferred && id == h::CODEX {
        // read the Codex transcript first (Codex runs now), then resume
        let pick = Summary { agent: r.agent.clone(), id: r.id.clone(), title: r.title.clone(), ..Default::default() };
        let cwd = root.to_string_lossy().into_owned();
        if codex_request(wb, json!({"op": "read", "sessionId": pick.id, "cwd": cwd}), Ext::Read { pick, reopen: false, resume: true }) {
            return Ok(());
        }
    }
    resume_now(wb, id, root)
}

fn resume_now(wb: &mut Workbench, id: &str, root: &Path) -> Result<(), String> {
    // the chat gets the Vault address when the local door is open (`vault::endpoint`); a chat
    // reopened from History gets a new one
    let extras = crate::vault::endpoint::extras_for(wb, id);
    let x = extras.as_ref().map(|e| e.id);
    let r = match wb.agent.history.restored.as_ref().filter(|r| r.agent == id).map(|r| r.state.clone()) {
        None => super::with_rt(wb, id, |rt, _| rt.new_session_with(root, Purpose::Chat, extras).map(|_| ())).unwrap_or_else(|| Err("the agent is not running".into())),
        Some(state) => {
            wb.agent.history.resumed += 1;
            super::with_rt(wb, id, |rt, _| rt.resume_session_with(root, Purpose::Chat, state, extras).map(|_| ())).unwrap_or_else(|| Err("the agent is not running".into()))
        }
    };
    if r.is_err() {
        crate::vault::endpoint::not_sent(wb, id, x);
    }
    r
}

/// A resume that could not even be asked for: the waiting message comes back.
fn resume_failed(wb: &mut Workbench, id: &str, e: String) {
    let waiting = wb.agent.conns.get_mut(id).is_some_and(|c| {
        c.creating_session = false;
        c.queued.take().is_some()
    });
    super::push_extra(wb, id, super::Extra::Error(e));
    if waiting {
        super::send::on_agent(wb, id, super::send::Event::StartFailed, Some(super::NOT_SENT.into()));
    }
    wb.agent.chat_dirty = true;
}

// ---------------------------------------------------------------- events

/// A chat session is ready (new or resumed): it is the folder's open chat.
pub fn on_session_ready(wb: &mut Workbench, agent: &str, session: &str) {
    if wb.agent.history.restored.as_ref().is_some_and(|r| r.agent == agent && r.id == session) {
        wb.agent.history.restored = None;
        // the notices about the past chat stay with it
        let from = super::extras_key(agent, &format!("~{agent}"));
        if let Some(x) = wb.agent.extras.remove(&from) {
            wb.agent.extras.entry(super::extras_key(agent, session)).or_default().extend(x);
        }
    }
    if let Some((key, _)) = folder(wb) {
        note_shown(wb, &key, agent, session);
        save(wb);
    }
}

/// A turn of a chat started: the index learns the chat (its first message is its title).
pub fn on_turn_started(wb: &mut Workbench, agent: &str, session: &str) {
    let Some((key, _)) = folder(wb) else { return };
    let chat = wb.agent.rt(agent).and_then(|rt| rt.session(session)).filter(|s| s.purpose == Some(Purpose::Chat));
    let Some(s) = chat else { return };
    let title = s.title.clone().or_else(|| s.transcript.iter().find_map(|t| if let ferrum_agent::runtime::TranscriptItem::User(u) = t { Some(u.clone()) } else { None })).unwrap_or_default();
    let now = now_ms();
    index(wb).touch(&key, agent, session, &title, now);
    note_shown(wb, &key, agent, session);
    save(wb);
}

/// New Chat: no past chat is shown and none reopens after a restart.
pub fn on_new_chat(wb: &mut Workbench) {
    wb.agent.history.restored = None;
    // a new chat is not a terminal chat's body
    super::termchat::unshow(wb);
    if let Some((key, _)) = folder(wb) {
        index(wb).set_open(&key, None);
        if crate::agent_mode::is_agent(wb) {
            index(wb).set_last(None);
        }
        save(wb);
    }
}

/// `(key, agent, id)` is the chat on screen: the folder's open chat, and in Agent Mode the
/// chat the next start without a path shows.
pub(crate) fn note_shown(wb: &mut Workbench, key: &str, agent: &str, id: &str) {
    let agent_mode = crate::agent_mode::is_agent(wb);
    let ix = index(wb);
    ix.set_open(key, Some((agent, id)));
    if agent_mode {
        ix.set_last(Some((key, agent, id)));
    }
}

/// The answer to one of our extension requests on an agent's connection.
pub fn ext_done(wb: &mut Workbench, agent: &str, req: i64, result: Result<Value, String>) {
    let Some(pos) = wb.agent.history.ext.iter().position(|(a, r, _)| a == agent && *r == req) else { return };
    let (_, _, what) = wb.agent.history.ext.remove(pos);
    match what {
        Ext::List { generation } => {
            let l = match result {
                Ok(v) => Listing::from_json(&v),
                Err(e) => Listing { items: Vec::new(), notes: vec![format!("Codex did not list its chats: {e}")] },
            };
            if let Some(g) = wb.agent.history.gather.as_mut().filter(|g| g.generation == generation) {
                g.codex = Some(l);
            }
            gather_done(wb);
        }
        Ext::Read { pick, reopen, resume } => {
            let t = result.map(|v| Transcript::from_json(&v));
            if resume {
                // fill the shown chat, then resume it (a failed read still resumes: Codex keeps
                // the conversation itself)
                if let Some(r) = wb.agent.history.restored.as_mut().filter(|r| r.agent == agent && r.id == pick.id) {
                    if let Ok(t) = &t {
                        let root = r.state.cwd.clone();
                        r.state = SessionState::restored(&r.id, &root, Some(&r.title), &t.items, RESTORED_MAX_BYTES);
                    }
                    r.deferred = false;
                }
                if let Err(e) = &t {
                    super::push_extra(wb, agent, super::Extra::Notice(format!("Codex did not return this chat's earlier messages ({e}).")));
                }
                let Some(root) = super::root(wb) else { return };
                if let Err(e) = resume_now(wb, agent, &root) {
                    resume_failed(wb, agent, e);
                }
                wb.agent.chat_dirty = true;
                return;
            }
            match t {
                Ok(t) => show_restored(wb, pick, t, false, reopen),
                Err(e) if !reopen => wb.notify(Level::Warning, &format!("Codex could not open this chat: {e}")),
                Err(_) => {}
            }
        }
        Ext::Delete { id } => match result {
            Ok(_) => wb.notify(Level::Info, "The chat was deleted in Codex."),
            Err(e) => wb.notify(Level::Warning, &format!("Codex did not delete the chat {id}: {e}")),
        },
    }
}

/// Answers of the background reads. Returns: redraw.
pub fn on_wake(wb: &mut Workbench, _cx: &mut Cx) -> bool {
    let mut redraw = false;
    while let Ok(m) = wb.agent.history.rx.try_recv() {
        redraw = true;
        match m {
            Msg::ClaudeList { generation, result } => {
                let l = result.unwrap_or_else(|e| Listing { items: Vec::new(), notes: vec![format!("Claude Code's chats could not be listed: {e}")] });
                if let Some(g) = wb.agent.history.gather.as_mut().filter(|g| g.generation == generation) {
                    g.claude = Some(l);
                }
                gather_done(wb);
            }
            // read for a folder the window has left since: not this folder's chat
            Msg::Transcript { key, .. } if key != folder(wb).map(|f| f.0) => {}
            Msg::Transcript { pick, reopen, result, .. } => match result {
                Ok(t) => show_restored(wb, pick, t, false, reopen),
                Err(e) if !reopen => wb.notify(Level::Warning, &format!("This chat could not be opened: {e}")),
                Err(e) => log::info!("chat history: the open chat of the last session was not reopened: {e}"),
            },
            Msg::Trashed { id, result } => match result {
                Ok(()) => wb.notify(Level::Info, "The Claude Code session file was moved to the trash."),
                Err(e) => wb.notify(Level::Warning, &format!("The session file of {id} was not moved to the trash: {e}")),
            },
        }
    }
    redraw
}

// ---------------------------------------------------------------- manage

pub fn pick_rename(wb: &mut Workbench, cx: &mut Cx) {
    start_pick(wb, cx, Purpose2::Rename);
}

pub fn pick_delete(wb: &mut Workbench, cx: &mut Cx) {
    start_pick(wb, cx, Purpose2::Delete);
}

/// Rename: Ferrum's own title for the chat (the agent's store is not changed).
pub(crate) fn rename(wb: &mut Workbench, s: Summary) {
    let title = s.title.clone();
    crate::quick_input::open_prompt(wb, "Rename the chat (empty: the agent's own title)", &title, Some(0..title.len()), move |wb, _cx, t| rename_to(wb, &s.agent, &s.id, &t));
}

pub fn rename_to(wb: &mut Workbench, agent: &str, id: &str, title: &str) {
    let Some((key, _)) = folder(wb) else { return };
    index(wb).rename(&key, agent, id, Some(title.trim()));
    save(wb);
    if let Some(r) = wb.agent.history.restored.as_mut().filter(|r| r.agent == agent && r.id == id) {
        r.title = h::one_line(title, h::TITLE_MAX);
    }
    wb.agent.chat_dirty = true;
}

/// Agent Mode's chat list: rename a chat of any folder (`key`: the index key).
pub(crate) fn rename_in(wb: &mut Workbench, key: &str, agent: &str, id: &str, title: &str) {
    index(wb).rename(key, agent, id, Some(title.trim()));
    save(wb);
    if folder(wb).is_some_and(|(k, _)| k == key)
        && let Some(r) = wb.agent.history.restored.as_mut().filter(|r| r.agent == agent && r.id == id)
    {
        r.title = h::one_line(title, h::TITLE_MAX);
    }
    wb.agent.chat_dirty = true;
}

/// Agent Mode's chat list: pin or unpin a chat of any folder.
pub(crate) fn pin_in(wb: &mut Workbench, key: &str, agent: &str, id: &str, pinned: bool) {
    index(wb).pin(key, agent, id, pinned);
    save(wb);
}

/// A chat title inside Ferrum's own quotation marks `“…”`. A title
/// is never Ferrum's words (a program's, an agent's or a rename), so it is quoted as a
/// program's notification is (`terminal_agent::quoted_notice`: `\` and every quotation mark
/// lookalike, U+201C and U+201D among them, escaped; hidden characters revealed; no mark at the
/// edges; bounded): it cannot close the quotation and go on as Ferrum's words.
fn quoted_title(title: &str) -> String {
    format!("\u{201c}{}\u{201d}", ferrum_agent::terminal_agent::quoted_notice(title))
}

/// Agent Mode's chat list: Delete... of a chat. The window's folder: the existing dialog
/// (with the agent's own record and the scratch folder); another folder: removed from
/// Ferrum's list only (its agent store is read in that folder).
pub(crate) fn delete_in(wb: &mut Workbench, key: &str, s: Summary) {
    if folder(wb).is_some_and(|(k, _)| k == key) {
        delete(wb, s);
        return;
    }
    let name = agent_name(wb, &s.agent);
    let detail = format!("{} is removed from Ferrum's chat list; {name} keeps its own record.", quoted_title(&s.title));
    let key = key.to_string();
    let m = crate::modal::Modal::new("Delete this chat from the history?", &detail, &["Remove from List", "Cancel"], 1, move |wb, _cx, c| {
        if c == 0 {
            index(wb).hide(&key, &s.agent, &s.id);
            save(wb);
        }
    });
    wb.show_modal(m);
}

/// Delete from the history: Ferrum's index (always); the agent's own record only when the
/// user asks for it too (Claude Code: the session file to the trash; Codex: `thread/delete`).
pub(crate) fn delete(wb: &mut Workbench, s: Summary) {
    let name = agent_name(wb, &s.agent);
    // a terminal chat whose program runs in this window: asked first; its program is
    // stopped and the chat removed (no "session file" choice: a terminal agent has none Ferrum
    // knows)
    if super::termchat::is_terminal(&s.agent) && super::termchat::is_running(wb, &s.id) {
        let detail = format!("{} is removed from Ferrum's chat list and its program is stopped.", quoted_title(&s.title));
        // (Terminal in chat) the entry's own sentence
        let message = match super::termchat::is_shell(&s.agent) {
            true => "A program is still running in this terminal. Stop it and delete the chat?".to_string(),
            false => format!("{name} is still running in this chat. Stop it and delete the chat?"),
        };
        let m = crate::modal::Modal::new(&message, &detail, &["Stop and Delete", "Cancel"], 1, move |wb, _cx, c| {
            if c == 0 {
                delete_now(wb, &s, false);
            }
        });
        wb.show_modal(m.irreversible(0));
        return;
    }
    let (extra, detail) = match s.agent.as_str() {
        h::CLAUDE => (Some("Delete the Agent's Session File Too"), format!("{} is removed from Ferrum's chat list. {name} keeps its own session file unless you delete it too (it is moved to the trash).", quoted_title(&s.title))),
        h::CODEX if codex_ready(wb) => (Some("Delete It in Codex Too"), format!("{} is removed from Ferrum's chat list. Codex keeps the chat unless you delete it there too (Codex's own thread/delete).", quoted_title(&s.title))),
        _ => (None, format!("{} is removed from Ferrum's chat list; {name} keeps its own record.", quoted_title(&s.title))),
    };
    let mut buttons: Vec<String> = vec!["Remove from List".into()];
    if let Some(x) = extra {
        buttons.push(x.into());
    }
    // a chat without a project: its scratch folder goes with it
    let scratch = scratch_folder(wb);
    let mut detail = detail;
    let trash = scratch.as_ref().map(|f| {
        let (n, more) = ferrum_agent::scratch::count_files(f, 10_000);
        buttons.push(format!("Delete Chat and Move Its Scratch Folder to the Trash ({n}{} file{})", if more { "+" } else { "" }, if n == 1 && !more { "" } else { "s" }));
        detail.push_str(" Its scratch folder is removed with it when it is empty.");
        buttons.len() - 1
    });
    buttons.push("Cancel".into());
    let cancel = buttons.len() - 1;
    let labels: Vec<&str> = buttons.iter().map(String::as_str).collect();
    let m = crate::modal::Modal::new("Delete this chat from the history?", &detail, &labels, cancel, move |wb, _cx, c| {
        if c == cancel {
            return;
        }
        if Some(c) == trash {
            delete_with_scratch_folder(wb, &s);
            return;
        }
        delete_now(wb, &s, c == 1);
        remove_scratch_if_empty(wb);
    });
    let m = if extra.is_some() { m.irreversible(1) } else { m };
    let m = match trash {
        Some(t) => m.irreversible(t),
        None => m,
    };
    wb.show_modal(m);
}

/// The window's folder when it is a scratch folder of this machine (computed again).
fn scratch_folder(wb: &Workbench) -> Option<PathBuf> {
    if !wb.trust.scratch || super::hostfs::folder_is_remote(wb) {
        return None;
    }
    super::root(wb).filter(|f| crate::agent_mode::scratch::is_scratch(f))
}

/// "Remove from List" of a scratch chat: an empty scratch folder is removed (`rmdir`).
fn remove_scratch_if_empty(wb: &mut Workbench) {
    let (Some(f), Ok(root)) = (scratch_folder(wb), crate::agent_mode::scratch::root()) else { return };
    match ferrum_agent::scratch::remove_if_empty(&root, &f) {
        Ok(true) => log::info!("empty scratch folder {} removed with its chat", f.display()),
        Ok(false) => {}
        Err(e) => wb.notify(Level::Warning, &format!("The scratch folder was not removed: {e}")),
    }
}

/// The third button: the chat's agent is stopped, the chat removed from the list, and its
/// scratch folder moved to the trash (never unlinked).
fn delete_with_scratch_folder(wb: &mut Workbench, s: &Summary) {
    let (Some(f), Ok(root)) = (scratch_folder(wb), crate::agent_mode::scratch::root()) else {
        wb.notify(Level::Warning, "This chat's scratch folder is not a scratch folder any more: nothing was moved.");
        return;
    };
    super::stop_all(wb, "scratch folder deleted");
    delete_now(wb, s, false);
    let op = ferrum_workspace::fsops::ResourceOp::Delete { path: f.clone(), recursive: true, ignore_if_not_exists: false };
    match ferrum_workspace::fsops::apply(&op, &[root]) {
        Ok(_) => wb.notify(Level::Info, "The chat was deleted and its scratch folder moved to the trash."),
        Err(e) => wb.notify(Level::Warning, &format!("The scratch folder was not moved to the trash: {e}")),
    }
}

pub fn delete_now(wb: &mut Workbench, s: &Summary, agent_too: bool) {
    let Some((key, _)) = folder(wb) else { return };
    // a terminal chat of this window goes with its entry: its program stopped (hangup,
    // then kill), its toast and its count dismissed
    if super::termchat::is_terminal(&s.agent) {
        super::termchat::forget(wb, &s.id);
    }
    index(wb).hide(&key, &s.agent, &s.id);
    save(wb);
    if wb.agent.history.restored.as_ref().is_some_and(|r| r.agent == s.agent && r.id == s.id) {
        wb.agent.history.restored = None;
        wb.agent.chat_dirty = true;
    }
    let live = wb.agent.conns.get(&s.agent).and_then(|c| c.rt.as_ref()).is_some_and(|rt| rt.session(&s.id).is_some());
    if live {
        // a deleted chat ends for the vault hub (its process may still run)
        crate::vault::hub::end_session(wb, &s.agent, &s.id);
    }
    // its key proposals' rows and notice go with it (they live in memory only)
    crate::vault::propose::chat_gone(wb, &s.agent, &s.id);
    if !agent_too {
        return;
    }
    if live {
        wb.notify(Level::Warning, "This chat is open in this window: it was removed from the list, its session file is kept.");
        return;
    }
    match s.agent.as_str() {
        h::CLAUDE => {
            let id = s.id.clone();
            claude_request(wb, json!({"op": "trash", "id": s.id}), move |v| Msg::Trashed { id, result: h::ops::error_of(&v).map_or(Ok(()), Err) });
        }
        h::CODEX => {
            let id = s.id.clone();
            if !codex_request(wb, json!({"op": "delete", "sessionId": id}), Ext::Delete { id: id.clone() }) {
                wb.notify(Level::Warning, "Codex is not running: the chat was removed from the list only.");
            }
        }
        _ => {}
    }
}

/// Clear History: Ferrum's list of this folder is emptied (the agents' stores keep their
/// chats; chats used after this are listed again).
pub fn clear(wb: &mut Workbench, _cx: &mut Cx) {
    if folder(wb).is_none() {
        return;
    }
    let m = crate::modal::Modal::new(
        "Clear the chat history of this folder?",
        "Every chat of this folder is removed from Ferrum's chat list. The agents keep their own session files; nothing is deleted.",
        &["Clear History", "Cancel"],
        1,
        |wb, _cx, c| {
            if c == 0 {
                clear_now(wb);
            }
        },
    );
    wb.show_modal(m);
}

pub fn clear_now(wb: &mut Workbench) {
    let Some((key, _)) = folder(wb) else { return };
    let now = now_ms();
    index(wb).clear(&key, now);
    save(wb);
    wb.agent.history.restored = None;
    wb.agent.chat_dirty = true;
}

/// Register the history commands (VS Code's chat history names where they exist).
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command;
    let c = &mut wb.commands;
    c.register(Command::new("workbench.action.chat.renameChat", "Rename Chat...", |wb, cx, _| pick_rename(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.deleteChat", "Delete Chat from History...", |wb, cx, _| pick_delete(wb, cx)).category("Chat"));
    c.register(Command::new("workbench.action.chat.clearHistory", "Clear Chat History...", |wb, cx, _| clear(wb, cx)).category("Chat"));
    c.register(
        Command::new("agent.test.history", "Chat History Action (test)", |wb, cx, a| {
            let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            // `"of": "current"` / `"previous"`: the agent's chat on screen, or the last one it
            // left (a test cannot know the session ids the bridge makes)
            let of = |which: &str| {
                let c = wb.agent.conns.get(&s("agent"));
                match which {
                    "current" => c.and_then(|c| c.session.clone()),
                    "previous" => c.and_then(|c| c.history.last().cloned()),
                    // the newest terminal chat of the window
                    "terminal" => wb.agent.term.current.clone(),
                    // the window's oldest terminal chat
                    "firstTerminal" => wb.agent.term.chats.first().map(|c| c.id.clone()),
                    _ => None,
                }
            };
            let id = of(&s("of")).unwrap_or_else(|| s("id"));
            let sum = Summary { agent: s("agent"), id, title: s("title"), ..Default::default() };
            match s("do").as_str() {
                "rename" => rename_to(wb, &sum.agent, &sum.id, &s("title")),
                "delete" => delete_now(wb, &sum, a.get("agentToo").and_then(Value::as_bool) == Some(true)),
                // the Delete dialog itself (the pick's choice)
                "deleteDialog" => delete(wb, sum),
                "open" => open_past(wb, cx, sum),
                "clear" => clear_now(wb),
                _ => {}
            }
        })
        .test_only(),
    );
}

pub fn dump(wb: &Workbench) -> Value {
    let hs = &wb.agent.history;
    json!({
        "restored": hs.restored.as_ref().map(|r| json!({
            "agent": r.agent, "id": r.id, "title": r.title, "deferred": r.deferred,
            "items": r.state.transcript.len(),
            "transcript": r.state.transcript.iter().map(|t| match t {
                ferrum_agent::runtime::TranscriptItem::User(x) => json!({"user": x}),
                ferrum_agent::runtime::TranscriptItem::Agent { text, .. } => json!({"agent": text.chars().take(400).collect::<String>()}),
                ferrum_agent::runtime::TranscriptItem::Thought { text, .. } => json!({"thought": text.chars().take(100).collect::<String>()}),
                ferrum_agent::runtime::TranscriptItem::Tool(id) => json!({"tool": r.state.tool_calls.get(id).and_then(|t| t.title.clone())}),
            }).collect::<Vec<_>>(),
        })),
        "pick": hs.last_pick.iter().map(|(g, l, d, i)| json!({"group": g, "label": l, "description": d, "id": i})).collect::<Vec<_>>(),
        "notes": hs.last_notes,
        "picksOpened": hs.picks_opened,
        "reads": hs.reads,
        "resumed": hs.resumed,
        "writes": hs.writes,
        "writerIdle": hs.handed == hs.flushed.load(std::sync::atomic::Ordering::Acquire),
        "gathering": hs.gather.is_some(),
        "open": hs.index.as_ref().and_then(|ix| folder(wb).and_then(|(k, _)| ix.open.get(&k).cloned())).map(|(a, i)| json!([a, i])),
        "indexEntries": hs.index.as_ref().map(|ix| ix.entries.len()),
    })
}

/// Test entry: the history has a writer (one write was made) and then changes in memory without a
/// `save`: only a flush before Agents turns off can put the change on disk.
pub(crate) fn entry_dirty(wb: &mut Workbench) {
    let _ = index(wb);
    save(wb);
    if let Some(ix) = wb.agent.history.index.as_mut() {
        ix.cleared.insert("pending-flush-marker".into(), 1);
    }
}

/// Test entry (`workbench.test.featureEntry`): the guarded starters, called directly.
pub(crate) fn entry_probe(wb: &mut Workbench) {
    save(wb);
    claude_request(wb, json!({"op": "list"}), |_| Msg::ClaudeList { generation: 0, result: Err("test".into()) });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_agent::history::Item;

    /// ms since the epoch of a UTC date and time.
    fn at(y: i64, mo: u32, d: u32, h: i64, mi: i64, s: i64) -> i64 {
        (ferrum_agent::routines::tz::days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s) * 1000
    }

    /// A WSL folder opened as a Windows share: the distribution user's store, under the
    /// Linux path, through the same share.
    #[test]
    fn a_wsl_share_folder_reads_the_distributions_store() {
        let p = wsl_store(r"\\wsl.localhost\Ubuntu\home\u\proj").unwrap();
        assert_eq!(p.claude_dir, PathBuf::from(r"\\wsl.localhost\Ubuntu\home\u\.claude"));
        assert_eq!(p.folders, ["/home/u/proj"]);
        assert_eq!(wsl_store(r"\\wsl$\Debian\root\x").unwrap().claude_dir, PathBuf::from(r"\\wsl.localhost\Debian\root\.claude"));
        assert_eq!(wsl_store(r"\\wsl$\Ubuntu\home\u\proj\").unwrap().folders, ["/home/u/proj"]);
        for f in [r"C:\Users\u\proj", "/home/u/proj", r"\\wsl.localhost\Ubuntu\srv\x", r"\\wsl.localhost\Ubuntu\home", r"\\server\share\home\u"] {
            assert_eq!(wsl_store(f), None, "{f}");
        }
    }

    #[test]
    fn day_groups_follow_local_calendar_days_around_midnight_and_the_seven_day_edge() {
        let utc = ferrum_agent::routines::Zone::utc();
        let g = |now: i64, ms: i64| day_group(&utc, now, ms).0;
        let late = at(2026, 11, 14, 23, 59, 50);
        let early = at(2026, 11, 15, 0, 0, 10);
        // just after midnight: the chat of 23:59 is yesterday's
        let after = at(2026, 11, 15, 0, 0, 30);
        assert_eq!(g(after, late), "Yesterday");
        assert_eq!(g(after, early), "Today");
        // just before midnight: both are today (a later one is never in the future's group)
        let before = at(2026, 11, 14, 23, 59, 59);
        assert_eq!(g(before, late), "Today");
        assert_eq!(g(before, early), "Today");
        // the 7-day edge: 6 calendar days back is "Last 7 days", 7 is "Older"
        assert_eq!(g(after, at(2026, 11, 9, 0, 0, 1)), "Last 7 days");
        assert_eq!(g(after, at(2026, 11, 8, 23, 59, 59)), "Older");
        assert_eq!(g(after, at(2026, 11, 13, 12, 0, 0)), "Last 7 days");
        assert_eq!(g(after, 0), "Older");
        // a zone east of UTC moves the boundary to its own midnight
        let ist = ferrum_agent::routines::Zone::posix("IST-5:30").unwrap();
        assert_eq!(day_group(&ist, at(2026, 11, 14, 18, 31, 0), at(2026, 11, 14, 18, 29, 0)).0, "Yesterday");
    }

    #[test]
    fn restored_state_is_sanitised() {
        let items = vec![Item::User("hi\u{202e}there".into()), Item::Tool { id: "t".into(), title: "Run \u{200b}ls".into(), name: String::new(), kind: "execute".into(), status: "completed".into(), output: "x".into() }];
        let s = SessionState::restored("id", Path::new("/w"), Some("T\u{202e}"), &items, 1 << 20);
        let ferrum_agent::runtime::TranscriptItem::User(u) = &s.transcript[0] else { panic!() };
        assert!(!u.contains('\u{202e}'), "{u}");
        let ferrum_agent::runtime::TranscriptItem::Tool(k) = &s.transcript[1] else { panic!() };
        assert!(!s.tool_calls[k].title.clone().unwrap_or_default().contains('\u{200b}'));
        assert!(!s.title.clone().unwrap_or_default().contains('\u{202e}'));
    }
}
