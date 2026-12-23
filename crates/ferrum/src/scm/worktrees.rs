//! The Worktrees section of Source Control: the window's worktree
//! state, the request queue, local and remote dispatch, the Show and Refresh commands and the
//! `/scm/worktrees` dump.
//!
//! One request runs at a time per window ([`WtState::busy`], its id). While one runs, scans
//! merge into one queued scan (the wider `SizeWhat` wins) and every other request (an action)
//! waits first-in first-out; an action is never dropped or replaced, and the queued scan runs
//! after the queued actions. Answers are matched by request id, never by
//! position: an answer whose id is not the one in flight (a request of an earlier folder or
//! connection) neither clears `busy` nor starts the next request; it is logged, and an
//! action's message is still shown.
//!
//! Locally a request runs on an SCM job thread ([`ops::handle`]); in a remote window the
//! server runs it (capability `git-worktrees`; it protects its own folder itself). Nothing
//! here runs by itself: a scan starts only from Show / Refresh, after an action ended, on the first repository state of a generation, or at an agent turn end (the size reminder); never on a schedule.

use super::jobs::JobResult;
use super::{SCM_VIEW_ID, ScmShared, Shared, worktrees_view};
use crate::commands::Command;
use crate::host::HostPath;
use crate::modal::Modal;
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_workspace::disk_usage::{Limits, Sizes};
use ferrum_workspace::git::worktrees::actions::Expect;
use ferrum_workspace::git::worktrees::{self, Creator, Row, ops};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const CAP: &str = ferrum_remote::version::CAP_GIT_WORKTREES;
const NOT_A_REPO: &str = "The open folder is not a Git repository.";

#[derive(Default)]
pub struct WtState {
    pub rows: Vec<Row>,
    pub sizes: HashMap<PathBuf, (Option<u64> /* Row::stamp_ms when sized */, Sizes)>,
    /// The id of the request in flight.
    pub busy: Option<u64>,
    /// At most one; scans merge with `SizeWhat::merge`.
    pub queued_scan: Option<ops::Request>,
    /// First in, first out; never dropped.
    pub queued_actions: VecDeque<ops::Request>,
    /// Scans started (dump-state; energy tests).
    pub scans: u64,
    /// The JSON of the last request sent (dump-state).
    pub last_request: Option<String>,
    pub error: Option<String>,
    /// A remote server without `git-worktrees`.
    pub unsupported: bool,
    pub expanded: bool,
    pub message: Option<String>,
    /// Calls of `worktrees_view::row_texts` (dump-state: a collapsed section builds none).
    pub texts_built: u64,
    /// The request in flight is a scan.
    running_scan: bool,
    next_id: u64,
    /// The folder and services generation the last request was sent for: its rows belong
    /// there, and its answer is lost when the generation changes.
    sent_for: Option<(HostPath, Option<u64>)>,
    /// Cancels the local request in flight (a scan stops early; an action is not cut short).
    cancel: Option<Arc<AtomicBool>>,
    /// The folder and generation `on_repo_open` already ran for (once per generation).
    opened_for: Option<(HostPath, Option<u64>)>,
    /// The agent worktrees' total as of the last scan, while the status bar reminder shows.
    pub reminder_total: Option<u64>,
    /// How many "passed the limit" notifications were sent in this run (dump-state).
    pub reminder_notices: u64,
    /// A turn end asked for a scan that has not answered yet.
    pub turn_end_pending: bool,
    /// The paths the last scan answer measured (dump-state).
    pub last_sized: Vec<PathBuf>,
    /// How many rows the last scan answer judged (dump-state; 0 for a light scan).
    pub last_judged: Option<usize>,
    /// A light scan was asked for or answered since the last full one: expanding the section
    /// runs a full scan.
    pub stale: bool,
    /// The ids of the actions sent and not answered yet: a late answer of one is shown.
    actions_sent: std::collections::HashSet<u64>,
}

/// The window has a folder with a live git service (not Agent Mode's dormant one).
fn available(wb: &Workbench) -> bool {
    wb.workspace.as_ref().is_some_and(|w| !w.git.is_dormant())
}

/// A host path as the host spells it (`RemotePath` as text on a remote host).
fn native(p: &HostPath) -> PathBuf {
    match p {
        HostPath::Local(p) => p.clone(),
        HostPath::Remote(r) => PathBuf::from(r.display().into_owned()),
    }
}

/// The paths every request protects: the window's folder and the opened repository's root
/// (the protection rule of `worktrees::is_protected` does the rest).
pub fn protect_list(wb: &Workbench, shared: &Shared) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    if let Some(ws) = wb.workspace.as_ref() {
        v.push(native(&ws.root));
    }
    if let Some(st) = shared.borrow().state.as_ref() {
        let r = native(&st.root);
        if !v.iter().any(|p| ferrum_platform::paths::eq(p, &r)) {
            v.push(r);
        }
    }
    v
}

/// A scan of every row with every size (Show, Refresh, the end of an action).
fn full_scan(wb: &Workbench, shared: &Shared) -> ops::Request {
    ops::Request::Scan { protect: protect_list(wb, shared), sizes: ops::SizeWhat::All, light: false }
}

/// The scans that start without a click (repository open, agent turn end) are light while
/// the section is collapsed: list and size, judge nothing (energy).
fn background_scan(wb: &Workbench, shared: &Shared, sizes: ops::SizeWhat) -> ops::Request {
    let light = !shared.borrow().wt.expanded;
    ops::Request::Scan { protect: protect_list(wb, shared), sizes, light }
}

/// The rows after a light scan: each listed row keeps its judgement from the last full scan
/// (matched by path, with the fresh stamp and activity); a row no full scan judged yet is the
/// light one (Not checked). Rows no longer listed go.
fn merge_light(old: &[Row], fresh: Vec<Row>) -> Vec<Row> {
    fresh
        .into_iter()
        .map(|lr| {
            let judged = old.iter().find(|o| ferrum_platform::paths::eq(&o.path, &lr.path) && o.note.as_deref() != Some(worktrees::NOTE_NOT_JUDGED));
            match judged {
                Some(o) => {
                    let mut k = o.clone();
                    k.stamp_ms = lr.stamp_ms;
                    k.last_activity_ms = k.last_activity_ms.max(lr.last_activity_ms);
                    k
                }
                None => lr,
            }
        })
        .collect()
}

/// Run `req` now when nothing runs; otherwise queue it: scans merge into the one
/// queued scan, actions wait in order and are never dropped.
pub fn request(wb: &mut Workbench, shared: &Shared, req: ops::Request) {
    if !req.is_scan() && route(wb) == Route::Offline {
        // It waits in the queue; the reconnect runs it (`on_generation`).
        let msg = waiting_text(&wb.host.label());
        shared.borrow_mut().wt.message = Some(msg.clone());
        wb.notify(Level::Info, &msg);
    }
    enqueue(&mut shared.borrow_mut().wt, req);
    pump(wb, shared);
}

fn enqueue(st: &mut WtState, req: ops::Request) {
    if matches!(req, ops::Request::Scan { light: true, .. }) {
        st.stale = true;
    }
    if req.is_scan() {
        st.queued_scan = Some(match st.queued_scan.take() {
            Some(old) => merge_scans(old, req),
            None => req,
        });
    } else {
        st.queued_actions.push_back(req);
    }
}

/// The message of an action queued while the remote host is offline.
fn waiting_text(host_label: &str) -> String {
    let host = if host_label.is_empty() { "the remote host" } else { host_label };
    format!("Waiting for the connection; the action will run when {host} reconnects.")
}

/// Where a request can go now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Local,
    Remote,
    /// The remote host is not connected: requests wait for the reconnect.
    Offline,
    /// A remote server without `git-worktrees`.
    Unsupported,
    /// Agent Mode: no git service, never a git process.
    Dormant,
    NoFolder,
    /// Neither a local folder nor a remote git service.
    NoService,
}

fn route(wb: &Workbench) -> Route {
    let Some(ws) = wb.workspace.as_ref() else { return Route::NoFolder };
    if ws.git.is_dormant() {
        return Route::Dormant;
    }
    if ws.git.is_remote() {
        if ws.git.remote_service().is_none() {
            return Route::NoService;
        }
        if wb.host.offline().is_some() {
            return Route::Offline;
        }
        if !wb.host.conn().is_some_and(|c| c.server_has(CAP)) {
            return Route::Unsupported;
        }
        return Route::Remote;
    }
    if ws.root.as_local().is_some() { Route::Local } else { Route::NoService }
}

/// What a pump does on `route`: `Ok(request to send)` (none while one runs, or while the
/// host is offline: the queue waits), or `Err(the warning to show)` when nothing queued can
/// run there: the queue is discarded, and a confirmation is never kept to run later (a scan
/// goes silently; actions are counted in the warning).
fn take_next(st: &mut WtState, route: Route) -> Result<Option<ops::Request>, Option<String>> {
    let why = match route {
        Route::Local | Route::Remote => return Ok(next_request(st)),
        Route::Offline => return Ok(None),
        Route::Unsupported => {
            st.unsupported = true;
            None
        }
        Route::Dormant => Some("this window switched to Agent Mode"),
        Route::NoFolder => Some("the folder was closed"),
        Route::NoService => Some("Git is not available for this folder"),
    };
    let n = st.queued_actions.len();
    st.queued_actions.clear();
    st.queued_scan = None;
    if n == 0 {
        return Err(None);
    }
    log::warn!("worktrees: {n} queued action(s) discarded ({route:?})");
    Err(Some(match why {
        Some(w) => format!("{n} worktree action(s) were not run: {w}."),
        None => format!("The remote server is too old for worktree cleanup; {n} action(s) were not run."),
    }))
}

/// The request to start now: none while one runs; else the oldest action, else the scan.
fn next_request(st: &mut WtState) -> Option<ops::Request> {
    if st.busy.is_some() {
        return None;
    }
    st.queued_actions.pop_front().or_else(|| st.queued_scan.take())
}

/// Takes the answer to `id` when it is the request in flight: `Some(was_scan)`, and nothing
/// runs any more. Any other id changes nothing (`None`).
fn accept(st: &mut WtState, id: u64) -> Option<bool> {
    if st.busy != Some(id) {
        return None;
    }
    st.busy = None;
    st.cancel = None;
    Some(st.running_scan)
}

/// One scan doing the work of both: the newer protect list, the union of the sizes.
fn merge_scans(old: ops::Request, new: ops::Request) -> ops::Request {
    match (old, new) {
        (ops::Request::Scan { sizes: a, light: la, .. }, ops::Request::Scan { protect, sizes: b, light: lb }) => {
            ops::Request::Scan { protect, sizes: a.merge(b), light: la && lb }
        }
        (_, new) => new,
    }
}

/// When idle, start the oldest queued action, else the queued scan.
fn pump(wb: &mut Workbench, shared: &Shared) {
    let r = route(wb);
    let next = take_next(&mut shared.borrow_mut().wt, r);
    match next {
        Ok(Some(req)) => send(wb, shared, req),
        Ok(None) | Err(None) => {}
        Err(Some(warning)) => wb.notify(Level::Warning, &warning),
    }
}

/// The window went dormant (Agent Mode, `scm::sync`): a remote request in flight is lost with
/// the service (a local one still answers, and its follow-up scan is discarded), and nothing
/// queued runs (see [`take_next`]).
pub fn on_dormant(wb: &mut Workbench, shared: &Shared) {
    let step = go_dormant(&mut shared.borrow_mut().wt);
    let Some(note) = step else { return };
    if let Some(n) = note {
        wb.notify(Level::Warning, &n);
    }
    pump(wb, shared);
}

/// The state side of [`on_dormant`]: a local request in flight is told to stop (no git
/// process goes on in an Agent Mode window, a scan stops early, Clean Up leaves the rows
/// it has not reached); a remote one is lost with the service, and an action among them may
/// not have run (the note). `None` when there is nothing to do; else `Some(note)` and the
/// queue is to be pumped (which discards it).
fn go_dormant(st: &mut WtState) -> Option<Option<String>> {
    if st.busy.is_some()
        && let Some(c) = st.cancel.as_ref()
    {
        c.store(true, Ordering::Relaxed);
    }
    let remote = st.sent_for.as_ref().is_some_and(|s| s.0.as_remote().is_some());
    if st.queued_actions.is_empty() && st.queued_scan.is_none() && !(st.busy.is_some() && remote) {
        return None;
    }
    let mut note = None;
    if remote && let Some(id) = st.busy.take() {
        log::warn!("worktrees: request {id} lost when the window went dormant");
        if !st.running_scan {
            note = Some(DORMANT_IN_FLIGHT.to_string());
        }
    }
    Some(note)
}

const DORMANT_IN_FLIGHT: &str = "This window switched to Agent Mode while a worktree action was sent; it may not have run. Refresh Worktrees to check.";

/// Sends `req` on a route [`take_next`] chose (`Local` or `Remote`).
fn send(wb: &mut Workbench, shared: &Shared, req: ops::Request) {
    // (The route was checked just before the request was taken: these cannot fail; if one
    // did, the user is told.)
    let not_sent = |wb: &mut Workbench, is_scan: bool| {
        if !is_scan {
            wb.notify(Level::Warning, "1 worktree action(s) were not run: Git is not available for this folder.");
        }
    };
    let Some(ws) = wb.workspace.as_ref() else { return not_sent(wb, req.is_scan()) };
    let sent_for = Some((ws.root.clone(), Some(ws.generation)));
    let json = req.to_json();
    let is_scan = req.is_scan();
    if ws.git.is_remote() {
        let Some(g) = ws.git.remote_service() else { return not_sent(wb, is_scan) };
        let mut sh = shared.borrow_mut();
        let st = &mut sh.wt;
        st.next_id += 1;
        let id = st.next_id;
        start(st, id, is_scan, json.clone(), sent_for, None);
        g.worktrees(id, json);
        return;
    }
    // Local: the repository's root (or the folder, before the first state) and the window's
    // folder, which `ops::handle` always protects.
    let Some(folder) = ws.root.as_local().map(|p| p.to_path_buf()) else { return not_sent(wb, is_scan) };
    let trusted = wb.is_trusted();
    let mut sh = shared.borrow_mut();
    let repo = sh.state.as_ref().and_then(|s| s.root.as_local().map(|p| p.to_path_buf())).unwrap_or_else(|| folder.clone());
    let env = ops::Env { repo, trusted, own_folder: Some(folder), codex_home: worktrees::codex_home(), limits: Limits::default() };
    let cancel = Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    sh.wt.next_id += 1;
    let id = sh.wt.next_id;
    start(&mut sh.wt, id, is_scan, json, sent_for, Some(cancel));
    let started = sh.jobs.spawn("worktrees", move || {
        // This process's environment is the git environment here, as for the git service.
        let run = || ferrum_workspace::git::with_env(None, || ops::handle(&env, req, &c));
        let resp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
            .unwrap_or_else(|_| ops::Response::Failed { message: "Git: the worktree request failed unexpectedly.".into() });
        JobResult::Worktrees { id, resp }
    });
    drop(sh);
    if !started {
        on_response(wb, shared, id, ops::Response::Failed { message: "Git: could not start a worker thread.".into() });
    }
}

fn start(st: &mut WtState, id: u64, is_scan: bool, json: String, sent_for: Option<(HostPath, Option<u64>)>, cancel: Option<Arc<AtomicBool>>) {
    st.busy = Some(id);
    st.running_scan = is_scan;
    st.sent_for = sent_for;
    st.cancel = cancel;
    st.last_request = Some(json);
    if is_scan {
        st.scans += 1;
    } else {
        st.actions_sent.insert(id);
    }
}

/// The answer to request `id`: a scan stores its rows and their sizes (each with the row's
/// `stamp_ms`); an action's message is shown and a full scan follows it. Then the next queued
/// action starts, else the queued scan.
pub fn on_response(wb: &mut Workbench, shared: &Shared, id: u64, resp: ops::Response) {
    let (accepted, was_action) = {
        let st = &mut shared.borrow_mut().wt;
        let was_action = st.actions_sent.remove(&id);
        (accept(st, id), was_action)
    };
    let Some(was_scan) = accepted else {
        // Not the request in flight: of an earlier folder or connection. It must not clear
        // `busy` nor start the next request; an action it reports is still shown.
        log::warn!("worktrees: answer {id} ignored (in flight: {:?})", shared.borrow().wt.busy);
        if let Some((level, message)) = late_toast(&resp, was_action) {
            log::warn!("worktrees: late answer {id}: {message}");
            wb.notify(level, &message);
        }
        return;
    };
    let mut toast: Option<(Level, String)> = None;
    let scanned = matches!(resp, ops::Response::Scanned(_));
    {
        let mut sh = shared.borrow_mut();
        let st = &mut sh.wt;
        match resp {
            ops::Response::Scanned(r) => {
                st.error = None;
                st.unsupported = false;
                st.last_sized = r.sizes.keys().cloned().collect();
                st.last_sized.sort();
                for row in &r.rows {
                    if let Some(s) = r.sizes.get(&row.path) {
                        st.sizes.insert(row.path.clone(), (row.stamp_ms, s.clone()));
                    }
                }
                st.sizes.retain(|p, _| r.rows.iter().any(|row| ferrum_platform::paths::eq(&row.path, p)));
                st.last_judged = Some(r.judged);
                st.stale = r.light;
                st.rows = if r.light { merge_light(&st.rows, r.rows) } else { r.rows };
            }
            ops::Response::Done { message, failed, .. } => {
                let level = if failed.is_empty() { Level::Info } else { Level::Warning };
                st.message = Some(message.clone());
                toast = Some((level, message));
            }
            ops::Response::Failed { message } => {
                if was_scan {
                    st.error = Some(message);
                } else {
                    st.message = Some(message.clone());
                    toast = Some((Level::Warning, message));
                }
            }
        }
    }
    if let Some((level, msg)) = toast {
        wb.notify(level, &msg);
    }
    if was_scan {
        shared.borrow_mut().wt.turn_end_pending = false;
        if scanned {
            update_reminder(wb, shared);
        }
    }
    if !was_scan {
        // The end of an action: the list changed (queued behind any waiting actions).
        let req = full_scan(wb, shared);
        request(wb, shared, req);
    } else {
        pump(wb, shared);
    }
}

/// What the user is told of an answer that came too late to count (of an earlier folder or
/// connection): an action's outcome is always shown, as a warning when it failed or anything
/// in it failed; a late scan (`was_action` false) is dropped silently.
fn late_toast(resp: &ops::Response, was_action: bool) -> Option<(Level, String)> {
    match resp {
        ops::Response::Done { message, failed, .. } => Some((if failed.is_empty() { Level::Info } else { Level::Warning }, message.clone())),
        ops::Response::Failed { message } if was_action => Some((Level::Warning, message.clone())),
        ops::Response::Failed { .. } | ops::Response::Scanned(_) => None,
    }
}

/// The folder or the services generation changed (`scm::sync`): the answer of a request sent
/// for the earlier one never counts (a local one is cancelled; a remote one is lost with its
/// connection), so `busy` is cleared. A different folder also drops the rows and what waits;
/// the same folder on a new connection keeps the queue and runs it.
pub fn on_generation(wb: &mut Workbench, shared: &Shared) {
    let now = wb.workspace.as_ref().map(|w| (w.root.clone(), Some(w.generation)));
    let mut note: Option<String> = None;
    let mut gone = false;
    {
        let mut sh = shared.borrow_mut();
        let st = &mut sh.wt;
        let Some(sent) = st.sent_for.clone() else { return };
        if Some(&sent) == now.as_ref() {
            return;
        }
        if let Some(id) = st.busy.take() {
            if let Some(c) = st.cancel.take() {
                c.store(true, Ordering::Relaxed);
            }
            log::warn!("worktrees: request {id} belongs to an earlier folder or connection");
            if !st.running_scan && sent.0.as_remote().is_some() {
                note = Some("The connection changed while a worktree action was sent; it may not have run. Refresh Worktrees to check.".into());
            }
        }
        let same_folder = now.as_ref().is_some_and(|(root, _)| *root == sent.0);
        st.sent_for = now.clone();
        if !same_folder {
            let dropped = st.queued_actions.len();
            st.queued_actions.clear();
            st.queued_scan = None;
            st.rows.clear();
            st.sizes.clear();
            st.error = None;
            st.message = None;
            st.unsupported = false;
            st.reminder_total = None;
            st.turn_end_pending = false;
            gone = true;
            if dropped > 0 {
                note = Some(format!("{dropped} waiting worktree action(s) were not run: the folder changed."));
            }
        }
    }
    if gone {
        wb.status.remove(REMINDER_ID);
    }
    if let Some(n) = note {
        wb.notify(Level::Warning, &n);
    }
    pump(wb, shared);
}

/// Show Worktrees / Refresh Worktrees. Registered for every window; in Agent Mode the command
/// gate refuses them (they are not Agent Mode commands) and a dormant git service makes them
/// no-ops.
pub fn register_commands(wb: &mut Workbench, shared: &Shared) {
    let sh = shared.clone();
    wb.commands.register(
        Command::new("git.worktrees.show", "Show Worktrees", move |wb, cx, _| {
            if !ready(wb, &sh) {
                return;
            }
            if let Some(i) = wb.sidebar.index_of(SCM_VIEW_ID) {
                wb.sidebar.active = i;
                wb.focus_sidebar(cx);
            }
            sh.borrow_mut().wt.expanded = true;
            let req = full_scan(wb, &sh);
            request(wb, &sh, req);
            cx.request_redraw();
        })
        .category("Git"),
    );
    let sh = shared.clone();
    wb.commands.register(
        Command::new("git.worktrees.refresh", "Refresh Worktrees", move |wb, cx, _| {
            scan_now(wb, &sh);
            cx.request_redraw();
        })
        .category("Git"),
    );
    register_actions(wb, shared);
}

/// The worktree actions. Each takes the row as it is painted (`Expect` of
/// that row: the worker refuses it if it changed since); a protected row is refused here,
/// without a request. On an older remote server no dialog is shown.
fn register_actions(wb: &mut Workbench, shared: &Shared) {
    let sh = shared.clone();
    wb.commands.register(
        Command::new("git.worktrees.cleanSafe", "Clean Up Safe Worktrees", move |wb, cx, _| {
            clean_safe(wb, &sh);
            cx.request_redraw();
        })
        .category("Git"),
    );
    let sh = shared.clone();
    wb.commands.register(
        Command::new("git.worktrees.deleteCache", "Delete Build Cache", move |wb, cx, args| {
            if let Some((row, size)) = action_row(wb, &sh, args, worktrees_view::Act::DeleteCache) {
                let protect = protect_list(wb, &sh);
                request(wb, &sh, ops::Request::DeleteCaches { protect, want: Expect::from_row(&row, size) });
            }
            cx.request_redraw();
        })
        .category("Git"),
    );
    let sh = shared.clone();
    wb.commands.register(
        Command::new("git.worktrees.delete", "Delete Worktree…", move |wb, cx, args| {
            if let Some((row, size)) = action_row(wb, &sh, args, worktrees_view::Act::Delete) {
                let sizes = sh.borrow().wt.sizes.get(&row.path).map(|(_, s)| s.clone());
                let want = Expect::from_row(&row, size);
                let s2 = sh.clone();
                let m = worktrees_view::delete_dialog(&row, sizes.as_ref()).with_result(move |wb, cx, c| {
                    if c == 0 {
                        let protect = protect_list(wb, &s2);
                        request(wb, &s2, ops::Request::Delete { protect, want });
                        cx.request_redraw();
                    }
                });
                show(wb, m);
            }
            cx.request_redraw();
        })
        .category("Git"),
    );
    let sh = shared.clone();
    wb.commands.register(
        Command::new("git.worktrees.prune", "Prune Stale Entries", move |wb, cx, _| {
            prune(wb, &sh);
            cx.request_redraw();
        })
        .category("Git"),
    );
    let sh = shared.clone();
    wb.commands.register(
        Command::new("git.worktrees.unlock", "Unlock Stale Lock", move |wb, cx, args| {
            unlock(wb, &sh, args);
            cx.request_redraw();
        })
        .category("Git"),
    );
}

/// The window can run a worktree action now: [`ready`], and not an older remote server
/// (then the user is told, and no dialog is shown).
fn action_ready(wb: &mut Workbench, shared: &Shared) -> bool {
    if !ready(wb, shared) {
        return false;
    }
    if shared.borrow().wt.unsupported || route(wb) == Route::Unsupported {
        wb.notify(Level::Warning, TOO_OLD);
        return false;
    }
    true
}

const TOO_OLD: &str = "The remote server is too old for worktree cleanup. Reconnect to update the Ferrum server to manage worktrees here.";

/// A dialog tied to the window's folder (dropped if another folder opens before it is answered).
fn show(wb: &mut Workbench, m: Modal) {
    let m = match wb.workspace.as_ref() {
        Some(ws) => m.for_folder(ws.root.clone()),
        None => m,
    };
    wb.show_modal(m);
}

/// The size the user saw of `row` (its `Sizes::total`), when measured.
fn painted_size(st: &WtState, row: &Row) -> Option<u64> {
    st.sizes.get(&row.path).map(|(_, s)| s.total())
}

/// The painted row named by `args.path`, with its painted size, for an action that may delete
/// something: none (and a message) when the window cannot act, the row is not listed, or `act`
/// is not offered for it (protected: its own words; in use, missing, containing a worktree:
/// the worker's words). Nothing is sent and no dialog is shown then.
fn action_row(wb: &mut Workbench, shared: &Shared, args: &Value, act: worktrees_view::Act) -> Option<(Row, Option<u64>)> {
    let (row, size) = listed_row(wb, shared, args)?;
    let why = {
        let sh = shared.borrow();
        worktrees_view::refusal(&row, sh.wt.sizes.get(&row.path).map(|(_, s)| s), act)
    };
    if let Some(why) = why {
        wb.notify(Level::Warning, &why);
        return None;
    }
    Some((row, size))
}

/// The painted row named by `args.path` (compared with `paths::eq`), after [`action_ready`].
fn listed_row(wb: &mut Workbench, shared: &Shared, args: &Value) -> Option<(Row, Option<u64>)> {
    if !action_ready(wb, shared) {
        return None;
    }
    let Some(p) = args.get("path").and_then(Value::as_str).map(PathBuf::from) else {
        wb.notify(Level::Info, "Choose a worktree in the Worktrees section of Source Control.");
        return None;
    };
    let found = {
        let sh = shared.borrow();
        sh.wt.rows.iter().find(|r| ferrum_platform::paths::eq(&r.path, &p)).map(|r| (r.clone(), painted_size(&sh.wt, r)))
    };
    if found.is_none() {
        wb.notify(Level::Info, &format!("'{}' is not listed as a worktree. Refresh Worktrees to check.", p.display()));
    }
    found
}

/// What Clean Up Safe Worktrees would delete now: the confirmation and the section's button
/// both say what is in it.
struct CleanPlan<'a> {
    rows: Vec<&'a Row>,
    /// The sum of the measured sizes of `rows`.
    freed: u64,
    /// A size in `freed` is partial or missing.
    at_least: bool,
}

/// `None` when no row is safe to delete.
fn clean_plan(st: &WtState) -> Option<CleanPlan<'_>> {
    let rows: Vec<&Row> = st.rows.iter().filter(|r| worktrees_view::is_clean_candidate(r)).collect();
    if rows.is_empty() {
        return None;
    }
    let freed = rows.iter().filter_map(|r| painted_size(st, r)).sum();
    let at_least = rows.iter().any(|r| st.sizes.get(&r.path).is_none_or(|(_, s)| s.partial));
    Some(CleanPlan { rows, freed, at_least })
}

/// The label of the section's clean-up button; `None` (no button) when no row is safe to delete.
pub fn clean_label(st: &WtState) -> Option<String> {
    clean_plan(st).map(|p| worktrees_view::clean_button_text(p.rows.len(), p.freed, p.at_least))
}

/// Clean Up Safe Worktrees: a confirmation listing the Safe rows as painted, then one request.
fn clean_safe(wb: &mut Workbench, shared: &Shared) {
    if !action_ready(wb, shared) {
        return;
    }
    let found = {
        let sh = shared.borrow();
        let st = &sh.wt;
        clean_plan(st).map(|p| {
            let want: Vec<Expect> = p.rows.iter().map(|r| Expect::from_row(r, painted_size(st, r))).collect();
            (worktrees_view::clean_dialog(&p.rows, p.freed, p.at_least), want)
        })
    };
    let Some((m, want)) = found else {
        wb.notify(Level::Info, "No worktree is safe to delete.");
        return;
    };
    let sh = shared.clone();
    let m = m.with_result(move |wb, cx, c| {
        if c == 0 {
            let protect = protect_list(wb, &sh);
            request(wb, &sh, ops::Request::CleanSafe { protect, want });
            cx.request_redraw();
        }
    });
    show(wb, m);
}

/// Prune Stale Entries: refused, naming the rows, when a painted Missing row
/// would lose commits or could not be judged; else a confirmation listing the entries it
/// forgets (Cancel default). With no Missing row painted, the request goes out with none
/// confirmed: the worker refuses any stale entry it finds then.
fn prune(wb: &mut Workbench, shared: &Shared) {
    if !action_ready(wb, shared) {
        return;
    }
    let (blockers, rows): (Vec<String>, Vec<Row>) = {
        let sh = shared.borrow();
        let stale: Vec<&Row> = sh.wt.rows.iter().filter(|r| !r.main && r.badge == worktrees::Badge::Missing).collect();
        (stale.iter().filter_map(|r| worktrees::prune_blocker(r)).collect(), stale.into_iter().cloned().collect())
    };
    if !blockers.is_empty() {
        wb.notify(Level::Warning, &format!("Prune Stale Entries was not run: {}.", blockers.join("; ")));
        return;
    }
    if rows.is_empty() {
        request(wb, shared, ops::Request::Prune { paths: Vec::new() });
        return;
    }
    let paths: Vec<PathBuf> = rows.iter().map(|r| r.path.clone()).collect();
    let refs: Vec<&Row> = rows.iter().collect();
    let sh = shared.clone();
    let m = worktrees_view::prune_dialog(&refs).with_result(move |wb, cx, c| {
        if c == 0 {
            request(wb, &sh, ops::Request::Prune { paths });
            cx.request_redraw();
        }
    });
    show(wb, m);
}

/// Unlock Stale Lock: a stale lock right away; a lock without a pid (or an unknown pid) after
/// a confirmation; a lock held by a running process not at all.
fn unlock(wb: &mut Workbench, shared: &Shared, args: &Value) {
    let Some((row, _)) = listed_row(wb, shared, args) else { return };
    let name = worktrees_view::display_name(&row);
    let Some(lock) = row.lock.clone() else {
        wb.notify(Level::Info, &format!("'{name}' is not locked."));
        return;
    };
    if let (Some(pid), Some(true)) = (lock.pid, lock.alive) {
        wb.notify(Level::Info, &format!("The lock on '{name}' is held by a running process (pid {pid})."));
        return;
    }
    let path = row.path.clone();
    // The reason the user saw: the worker refuses a lock that changed since.
    let reason = lock.reason.clone();
    match worktrees_view::unlock_dialog(&row) {
        None => {
            let protect = protect_list(wb, shared);
            request(wb, shared, ops::Request::Unlock { protect, path, reason, allow_unknown: false });
        }
        Some(m) => {
            let sh = shared.clone();
            let m = m.with_result(move |wb, cx, c| {
                if c == 0 {
                    let protect = protect_list(wb, &sh);
                    request(wb, &sh, ops::Request::Unlock { protect, path, reason, allow_unknown: true });
                    cx.request_redraw();
                }
            });
            show(wb, m);
        }
    }
}

/// A full scan for a click on the section's Refresh button or its first expansion: what
/// Refresh Worktrees does.
pub fn scan_now(wb: &mut Workbench, shared: &Shared) {
    if !ready(wb, shared) {
        return;
    }
    let req = full_scan(wb, shared);
    request(wb, shared, req);
}

/// The one line the expanded section shows while it has no rows: a server that cannot manage
/// worktrees, the error of the scan, or the scan in progress.
pub fn note_text(st: &WtState) -> Option<String> {
    if st.unsupported {
        Some(super::worktrees_view::UNSUPPORTED.to_string())
    } else if let Some(e) = &st.error {
        Some(e.clone())
    } else if st.busy.is_some() {
        Some("Scanning worktrees…".to_string())
    } else {
        None
    }
}

/// Show Worktrees has something to show now: a repository is open, and its host can list and
/// clean worktrees (no in Agent Mode, offline and with an older remote server).
pub fn can_show(wb: &mut Workbench) -> bool {
    if !matches!(route(wb), Route::Local | Route::Remote) {
        return false;
    }
    super::shared(wb).is_some_and(|s| s.borrow().is_repo == Some(true))
}

/// The window can ask for worktrees: a live git service on a folder that may be a repository
/// (else a message, and nothing is sent).
fn ready(wb: &mut Workbench, shared: &Shared) -> bool {
    if !available(wb) {
        if wb.workspace.is_none() {
            wb.notify(Level::Info, NOT_A_REPO);
        }
        return false;
    }
    if shared.borrow().is_repo == Some(false) {
        wb.notify(Level::Info, NOT_A_REPO);
        return false;
    }
    true
}

// ---------------------------------------------------------------------------- the reminder

const REMINDER_ID: &str = "scm.worktrees.reminder";
const REMINDER_SETTING: &str = "git.agentWorktrees.sizeReminder";

/// `git.agentWorktrees.sizeReminder` in GB; 0 (or anything unusable) is off.
fn reminder_gb(wb: &Workbench) -> f64 {
    wb.settings.value(REMINDER_SETTING).as_f64().filter(|g| g.is_finite() && *g > 0.0).unwrap_or(0.0)
}

/// True once per folder and services generation, when its first repository state is there.
pub fn first_state(wb: &Workbench, shared: &Shared) -> bool {
    let Some(ws) = wb.workspace.as_ref() else { return false };
    let mut sh = shared.borrow_mut();
    if sh.state.is_none() {
        return false;
    }
    let now = Some((ws.root.clone(), Some(ws.generation)));
    if sh.wt.opened_for == now {
        return false;
    }
    sh.wt.opened_for = now;
    true
}

/// The first repository state of a git service generation (`scm::sync`): one scan of the
/// agent worktrees' sizes, unless the reminder is off. Never repeated on a schedule.
pub fn on_repo_open(wb: &mut Workbench, shared: &Shared) {
    if !available(wb) || reminder_gb(wb) == 0.0 {
        return;
    }
    let req = background_scan(wb, shared, ops::SizeWhat::Agent);
    request(wb, shared, req);
}

/// An agent turn ended (F2; also an inline turn): a scan that sizes only the worktrees that are
/// new or whose stamp changed since they were sized. No-op without a Source Control view, in
/// Agent Mode (no repository), for a folder that is no repository, or with the reminder
/// off. It merges with a queued scan.
pub fn on_agent_turn_end(wb: &mut Workbench) {
    if !available(wb) || reminder_gb(wb) == 0.0 {
        return;
    }
    let Some(shared) = super::shared(wb) else { return };
    if shared.borrow().is_repo == Some(false) {
        return;
    }
    let known = shared.borrow().wt.sizes.iter().map(|(p, (stamp, _))| (p.clone(), *stamp)).collect();
    let sizes = ops::SizeWhat::Changed { known, also: Vec::new() };
    shared.borrow_mut().wt.turn_end_pending = true;
    let req = background_scan(wb, &shared, sizes);
    request(wb, &shared, req);
}

/// What the notification and the status bar tooltip say. The size covers every agent worktree
/// of the repository, also those in use, so it does not call them old or safe to delete.
fn usage_text(size: &str, limit_gb: Option<f64>) -> String {
    let over = limit_gb.map(|gb| format!(", more than {gb} GB")).unwrap_or_default();
    format!("Agent copies of this project (worktrees) use {size}{over}.")
}

/// Shows or removes the status bar reminder (after every scan answer).
pub fn update_reminder(wb: &mut Workbench, shared: &Shared) {
    let gb = reminder_gb(wb);
    let total = agent_total(&shared.borrow().wt);
    let was_over = shared.borrow().wt.reminder_total.is_some();
    if gb == 0.0 || (total as f64) <= gb * 1e9 {
        shared.borrow_mut().wt.reminder_total = None;
        wb.status.remove(REMINDER_ID);
        return;
    }
    shared.borrow_mut().wt.reminder_total = Some(total);
    let size = ferrum_workspace::disk_usage::human_bytes(total);
    if !was_over {
        // A crossing (not over before): one notification. Scans that still find it over say nothing.
        shared.borrow_mut().wt.reminder_notices += 1;
        let review = crate::notify::ToastAction::new("Free Up Space", "git.worktrees.show", serde_json::Value::Null);
        let message = format!("{} Free up space?", usage_text(&size, None));
        log::warn!("{message}");
        wb.toasts.push_keyed(REMINDER_ID, Level::Warning, &message, vec![review], false);
    }
    let item = crate::statusbar::StatusItem::new(REMINDER_ID, format!("Agent worktrees {size}"))
        .left(98)
        .dot(wb.theme.state_warning)
        .command("git.worktrees.show")
        .tooltip(&format!("{} Click to free up space.", usage_text(&size, Some(gb))));
    wb.status.set(item);
}

/// The total size of the Claude Code and Codex worktrees' last measured sizes.
pub fn agent_total(st: &WtState) -> u64 {
    st.rows
        .iter()
        .filter(|r| !r.main && matches!(r.creator, Creator::ClaudeCode | Creator::Codex))
        .filter_map(|r| st.sizes.get(&r.path))
        .map(|(_, s)| s.total())
        .sum()
}

fn row_json(r: &Row, sizes: Option<&Sizes>) -> Value {
    let caches: serde_json::Map<String, Value> = sizes.map(|s| s.caches.iter().map(|c| (c.rel.clone(), json!(c.bytes))).collect()).unwrap_or_default();
    json!({
        "path": r.path.display().to_string(),
        "name": r.name,
        "branch": r.branch,
        "badge": serde_json::to_value(r.badge).unwrap_or(Value::Null),
        "creator": serde_json::to_value(r.creator).unwrap_or(Value::Null),
        "protected": r.protected,
        "containsWorktree": r.contains_worktree,
        "lock": r.lock.as_ref().map(|l| serde_json::to_value(l).unwrap_or(Value::Null)),
        "lost": r.lost.iter().map(|c| json!({"oid": c.oid, "subject": c.subject})).collect::<Vec<_>>(),
        "changes": r.changes.iter().map(|c| format!("{} {}", c.code, c.path)).collect::<Vec<_>>(),
        "ignoredOther": r.ignored_other,
        "code": sizes.map(|s| s.code),
        "caches": caches,
        "partial": sizes.is_some_and(|s| s.partial),
        "lastActivityMs": r.last_activity_ms,
        "note": r.note,
    })
}

/// dump-state `/scm/worktrees`.
pub fn dump(sh: &ScmShared) -> Value {
    let st = &sh.wt;
    json!({
        "rows": st.rows.iter().map(|r| row_json(r, st.sizes.get(&r.path).map(|(_, s)| s))).collect::<Vec<_>>(),
        "busy": st.busy.is_some(),
        "queuedActions": st.queued_actions.len(),
        "queuedScan": st.queued_scan.is_some(),
        "scans": st.scans,
        "lastRequest": st.last_request,
        "agentTotal": agent_total(st),
        "error": st.error,
        "unsupported": st.unsupported,
        "expanded": st.expanded,
        "message": st.message,
        "textsBuilt": st.texts_built,
        "reminder": { "total": st.reminder_total, "notices": st.reminder_notices, "turnEndPending": st.turn_end_pending },
        "lastSized": st.last_sized.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "lastJudged": st.last_judged,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ops::{Request, SizeWhat};

    fn scan(sizes: SizeWhat) -> Request {
        Request::Scan { protect: vec![PathBuf::from("/w")], sizes, light: false }
    }

    fn light(sizes: SizeWhat) -> Request {
        Request::Scan { protect: vec![PathBuf::from("/w")], sizes, light: true }
    }

    #[test]
    fn a_late_answer_is_shown_with_its_level() {
        let done = |failed: Vec<(PathBuf, String)>| ops::Response::Done { message: "m".into(), removed: Vec::new(), failed, freed: 0 };
        assert_eq!(late_toast(&done(Vec::new()), true), Some((Level::Info, "m".to_string())));
        assert_eq!(late_toast(&done(vec![(PathBuf::from("/a"), "r".into())]), true), Some((Level::Warning, "m".to_string())));
        assert_eq!(late_toast(&ops::Response::Failed { message: "no".into() }, true), Some((Level::Warning, "no".to_string())));
        assert_eq!(late_toast(&ops::Response::Failed { message: "scan".into() }, false), None, "a late scan's failure");
        let scanned = ops::Response::Scanned(ops::ScanResult { rows: Vec::new(), sizes: Default::default(), light: false, judged: 0 });
        assert_eq!(late_toast(&scanned, false), None);
        // The ids of sent actions are remembered until answered, early or late.
        let mut st = WtState::default();
        start(&mut st, 4, false, String::new(), None, None);
        start(&mut st, 5, true, String::new(), None, None);
        assert!(st.actions_sent.contains(&4) && !st.actions_sent.contains(&5));
    }

    #[test]
    fn a_light_scan_merges_light_only_with_light() {
        let mut st = WtState { busy: Some(1), running_scan: true, ..Default::default() };
        enqueue(&mut st, light(SizeWhat::Agent));
        enqueue(&mut st, light(SizeWhat::None));
        assert!(matches!(&st.queued_scan, Some(Request::Scan { light: true, .. })));
        enqueue(&mut st, scan(SizeWhat::None));
        assert!(matches!(&st.queued_scan, Some(Request::Scan { light: false, sizes: SizeWhat::Agent, .. })), "a full scan wins: {:?}", st.queued_scan);
        enqueue(&mut st, light(SizeWhat::None));
        assert!(matches!(&st.queued_scan, Some(Request::Scan { light: false, .. })));
    }

    #[test]
    fn a_light_answer_keeps_the_judged_rows() {
        let mk = |p: &str, badge: worktrees::Badge, note: Option<&str>, stamp: u64| Row {
            badge,
            note: note.map(str::to_string),
            stamp_ms: Some(stamp),
            last_activity_ms: Some(stamp),
            ..test_row(p)
        };
        let old = vec![mk("/a", worktrees::Badge::Safe, None, 1), mk("/b", worktrees::Badge::NotChecked, Some(worktrees::NOTE_NOT_JUDGED), 1), mk("/gone", worktrees::Badge::HasWork, None, 1)];
        let fresh = vec![
            mk("/a", worktrees::Badge::NotChecked, Some(worktrees::NOTE_NOT_JUDGED), 5),
            mk("/b", worktrees::Badge::NotChecked, Some(worktrees::NOTE_NOT_JUDGED), 6),
            mk("/new", worktrees::Badge::NotChecked, Some(worktrees::NOTE_NOT_JUDGED), 7),
        ];
        let rows = merge_light(&old, fresh);
        let got: Vec<(&str, worktrees::Badge, Option<u64>)> = rows.iter().map(|r| (r.name.as_str(), r.badge, r.stamp_ms)).collect();
        assert_eq!(
            got,
            vec![("/a", worktrees::Badge::Safe, Some(5)), ("/b", worktrees::Badge::NotChecked, Some(6)), ("/new", worktrees::Badge::NotChecked, Some(7))]
        );
        assert_eq!(rows[0].last_activity_ms, Some(5));
    }

    #[test]
    fn turn_ends_during_a_scan_coalesce() {
        // Two turn ends while a scan runs (on_agent_turn_end -> request -> enqueue): one queued
        // scan whose sizes are the union; nothing else is queued, no scan is started.
        let changed = |k: &[(&str, Option<u64>)]| {
            scan(SizeWhat::Changed { known: k.iter().map(|(p, v)| (PathBuf::from(p), *v)).collect(), also: Vec::new() })
        };
        let mut st = WtState { busy: Some(1), running_scan: true, scans: 1, ..Default::default() };
        enqueue(&mut st, changed(&[("/a", Some(1)), ("/b", Some(2))]));
        enqueue(&mut st, changed(&[("/a", Some(1)), ("/b", Some(3))]));
        assert_eq!(st.scans, 1);
        assert!(st.queued_actions.is_empty());
        let Some(Request::Scan { sizes: SizeWhat::Changed { known, .. }, .. }) = &st.queued_scan else { panic!("{:?}", st.queued_scan) };
        assert_eq!(known.len(), 1, "only the stamp both agree on stays known: {known:?}");
        // The repository-open scan (Agent) absorbs a turn end's.
        enqueue(&mut st, scan(SizeWhat::Agent));
        assert!(matches!(&st.queued_scan, Some(Request::Scan { sizes: SizeWhat::Agent, .. })));
    }

    #[test]
    fn scans_merge_and_actions_wait_in_order() {
        let mut st = WtState { busy: Some(1), running_scan: true, ..Default::default() };
        enqueue(&mut st, scan(SizeWhat::Agent));
        enqueue(&mut st, Request::Prune { paths: vec![] });
        enqueue(&mut st, scan(SizeWhat::All));
        enqueue(&mut st, Request::Unlock { protect: Vec::new(), path: PathBuf::from("/w/a"), reason: String::new(), allow_unknown: false });
        enqueue(&mut st, scan(SizeWhat::None));
        assert_eq!(st.queued_actions.len(), 2);
        assert_eq!(st.queued_scan, Some(scan(SizeWhat::All)));
        // Nothing starts while one runs; a stale answer changes nothing.
        assert_eq!(next_request(&mut st), None);
        assert_eq!(accept(&mut st, 7), None);
        assert_eq!(st.busy, Some(1));
        assert_eq!(accept(&mut st, 1), Some(true));
        assert_eq!(st.busy, None);
        assert_eq!(next_request(&mut st), Some(Request::Prune { paths: vec![] }));
        assert!(matches!(next_request(&mut st), Some(Request::Unlock { .. })));
        assert_eq!(next_request(&mut st), Some(scan(SizeWhat::All)));
        assert_eq!(next_request(&mut st), None);
    }

    #[test]
    fn agent_total_counts_agent_rows_only() {
        let mut st = WtState::default();
        let row = |p: &str, main: bool, creator: Creator| Row { main, protected: main, creator, ..test_row(p) };
        st.rows = vec![row("/m", true, Creator::Main), row("/a", false, Creator::ClaudeCode), row("/c", false, Creator::Codex), row("/u", false, Creator::User)];
        for (p, n) in [("/m", 1000u64), ("/a", 20), ("/c", 300), ("/u", 4000)] {
            st.sizes.insert(PathBuf::from(p), (None, Sizes { code: n, ..Default::default() }));
        }
        assert_eq!(agent_total(&st), 320);
    }

    fn test_row(p: &str) -> Row {
        Row {
            path: PathBuf::from(p),
            name: p.into(),
            head: None,
            branch: None,
            main: false,
            protected: false,
            contains_worktree: false,
            creator: Creator::ClaudeCode,
            badge: worktrees::Badge::Safe,
            lock: None,
            holders: Vec::new(),
            bases: Vec::new(),
            lost: Vec::new(),
            changes: Vec::new(),
            changes_more: 0,
            ignored_other: Vec::new(),
            ignored_other_count: 0,
            stamp_ms: None,
            last_activity_ms: None,
            note: None,
            git_dir: None,
        }
    }

    /// The amount on the button is the one the confirmation gives, for the same rows.
    #[test]
    fn the_clean_button_says_what_the_dialog_says() {
        let mut st = WtState::default();
        assert_eq!(clean_label(&st), None);
        let row = |p: &str, badge: worktrees::Badge| Row { badge, ..test_row(p) };
        st.rows = vec![
            Row { main: true, protected: true, ..test_row("/main") },
            Row { protected: true, ..test_row("/window") },
            Row { contains_worktree: true, ..test_row("/outer") },
            row("/work", worktrees::Badge::HasWork),
            row("/used", worktrees::Badge::InUse),
            row("/unknown", worktrees::Badge::NotChecked),
            row("/gone", worktrees::Badge::Missing),
        ];
        let size = |st: &mut WtState, p: &str, code: u64, partial: bool| {
            st.sizes.insert(PathBuf::from(p), (None, Sizes { code, partial, ..Default::default() }));
        };
        for p in ["/main", "/window", "/outer", "/work", "/used", "/unknown", "/gone"] {
            size(&mut st, p, 9_000_000_000, false);
        }
        assert_eq!(clean_label(&st), None, "nothing here is safe to delete");
        st.rows.extend([row("/a", worktrees::Badge::Safe), row("/b", worktrees::Badge::Safe)]);
        let footer = |st: &WtState| {
            let p = clean_plan(st).unwrap();
            assert_eq!(p.rows.len(), 2);
            worktrees_view::clean_dialog(&p.rows, p.freed, p.at_least).summary.unwrap().footer
        };
        // Not measured: no amount in either.
        assert_eq!(clean_label(&st).unwrap(), "Clean up 2 worktrees");
        assert!(!footer(&st).contains("Frees"), "{}", footer(&st));
        // One of the two measured, then both, then one only in part.
        size(&mut st, "/a", 1_200_000_000, false);
        assert_eq!(clean_label(&st).unwrap(), "Free up at least 1.2 GB");
        assert!(footer(&st).starts_with("Frees at least 1.2 GB."), "{}", footer(&st));
        size(&mut st, "/b", 3_000_000_000, false);
        assert_eq!(clean_label(&st).unwrap(), "Free up 4.2 GB");
        assert!(footer(&st).starts_with("Frees about 4.2 GB."), "{}", footer(&st));
        size(&mut st, "/b", 3_000_000_000, true);
        assert_eq!(clean_label(&st).unwrap(), "Free up at least 4.2 GB");
        assert!(footer(&st).starts_with("Frees at least 4.2 GB."), "{}", footer(&st));
    }

    fn unlock() -> Request {
        Request::Unlock { protect: Vec::new(), path: PathBuf::from("/w/a"), reason: String::new(), allow_unknown: false }
    }

    #[test]
    fn a_dormant_window_runs_nothing_and_says_so_once() {
        // In flight when the window went dormant: the queue is still discarded.
        let mut st = WtState { busy: Some(3), ..Default::default() };
        enqueue(&mut st, Request::Prune { paths: vec![] });
        enqueue(&mut st, unlock());
        enqueue(&mut st, scan(SizeWhat::All));
        let msg = take_next(&mut st, Route::Dormant).unwrap_err();
        assert_eq!(msg.as_deref(), Some("2 worktree action(s) were not run: this window switched to Agent Mode."));
        assert!(st.queued_actions.is_empty() && st.queued_scan.is_none());
        st.busy = None;
        // Nothing to start (no git process), and no second toast.
        assert_eq!(take_next(&mut st, Route::Dormant), Err(None));
        enqueue(&mut st, scan(SizeWhat::All));
        assert_eq!(take_next(&mut st, Route::Dormant), Err(None));
        assert!(st.queued_scan.is_none());
    }

    #[test]
    fn an_older_server_says_how_many_actions_did_not_run() {
        let mut st = WtState::default();
        enqueue(&mut st, Request::Prune { paths: vec![] });
        enqueue(&mut st, scan(SizeWhat::All));
        let msg = take_next(&mut st, Route::Unsupported).unwrap_err();
        assert_eq!(msg.as_deref(), Some("The remote server is too old for worktree cleanup; 1 action(s) were not run."));
        assert!(st.unsupported && st.queued_actions.is_empty() && st.queued_scan.is_none());
        for (route, text) in [(Route::NoFolder, "1 worktree action(s) were not run: the folder was closed."), (Route::NoService, "1 worktree action(s) were not run: Git is not available for this folder.")] {
            enqueue(&mut st, unlock());
            assert_eq!(take_next(&mut st, route), Err(Some(text.to_string())));
        }
    }

    #[test]
    fn going_dormant_stops_a_local_request_and_says_a_remote_action_may_not_have_run() {
        // Local, in flight: its cancel flag is set; nothing else to do.
        let flag = Arc::new(AtomicBool::new(false));
        let mut st = WtState { busy: Some(1), cancel: Some(flag.clone()), sent_for: Some((HostPath::Local(PathBuf::from("/w")), None)), ..Default::default() };
        assert_eq!(go_dormant(&mut st), None);
        assert!(flag.load(Ordering::Relaxed));
        assert_eq!(st.busy, Some(1), "a local request still answers");
        // Remote action in flight: lost, and the user is told.
        let remote = HostPath::Remote(ferrum_remote::RemotePath::parse("/w").unwrap());
        let mut st = WtState { busy: Some(2), sent_for: Some((remote.clone(), Some(1))), ..Default::default() };
        assert_eq!(go_dormant(&mut st), Some(Some(DORMANT_IN_FLIGHT.to_string())));
        assert_eq!(st.busy, None);
        assert_eq!(go_dormant(&mut st), None, "said once");
        // Remote scan in flight: lost silently.
        let mut st = WtState { busy: Some(3), running_scan: true, sent_for: Some((remote, Some(1))), ..Default::default() };
        assert_eq!(go_dormant(&mut st), Some(None));
    }

    #[test]
    fn an_action_queued_offline_names_the_host() {
        assert_eq!(waiting_text("SSH: box"), "Waiting for the connection; the action will run when SSH: box reconnects.");
        assert_eq!(waiting_text(""), "Waiting for the connection; the action will run when the remote host reconnects.");
    }

    #[test]
    fn an_offline_host_keeps_the_queue_until_it_reconnects() {
        let mut st = WtState::default();
        enqueue(&mut st, Request::Prune { paths: vec![] });
        assert_eq!(take_next(&mut st, Route::Offline), Ok(None));
        assert_eq!(st.queued_actions.len(), 1);
        assert_eq!(take_next(&mut st, Route::Remote), Ok(Some(Request::Prune { paths: vec![] })));
    }
}
