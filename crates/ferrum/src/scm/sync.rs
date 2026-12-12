//! Git sync, as VS Code's git extension does it (`extensions/git`: `statusbar.ts`
//! `SyncStatusBar`, `commands.ts` `sync` / `pull` / `pullRebase` / `push` / `fetch` /
//! `publish`, `actionButton.ts`, `autofetch.ts`):
//!
//! * the **Synchronize Changes** status item right of the branch item (`$(sync)` + VS Code's
//!   `syncLabel`, `{behind}↓ {ahead}↑`, when either is non-zero; tooltip = VS Code's
//!   `syncTooltip`); it runs `git.sync`. While a user's sync / pull / push / fetch / publish
//!   runs: a spinning icon, no command, tooltip "Synchronizing Changes...". A named branch
//!   with a commit and no upstream, when the repository has a remote: **Publish Branch**
//!   (`$(cloud-upload)`, `git.publish`). Detached HEAD, an unborn branch, no remote, an
//!   untrusted folder (VS Code disables git in Restricted Mode), an unreachable host or a
//!   WSL server without `git-sync`: no item. It is recomputed from the repository state the
//!   branch item uses (no polling of its own).
//! * the commands `git.sync`, `git.pull`, `git.pullRebase`, `git.push`, `git.fetch`,
//!   `git.publish`, `git.showOutput`; the sync confirmation (`git.confirmSync`) and
//!   `git.rebaseWhenSync`.
//! * the operations themselves run in `ferrum_workspace::git::net` — locally on a worker
//!   thread, in a WSL window on the server (`GitNetReq`, protocol 7) — one at a time,
//!   cancellable (a progress notification with **Cancel** appears when one takes longer
//!   than [`PROGRESS_TOAST_AFTER`]); success is silent (as VS Code), failures show VS Code's
//!   message with **Open Git Log** (the Output panel's "Git" channel, `scm::gitlog`), an
//!   authentication failure also **Open in Terminal** (the command typed, not run).
//! * `git.autofetch` (default off) / `git.autofetchPeriod`: ONE one-shot timer, armed only
//!   while the setting is on, the folder is trusted and is a repository; nothing at all
//!   while it is off.

use super::{SCM_VIEW_ID, ScmShared, Shared};
use crate::commands::Command;
use crate::icons::Icon;
use crate::menu::MenuEntry;
use crate::modal::Modal;
use crate::notify::{Level, ToastAction};
use crate::quick_input::{self, QuickItem};
use crate::statusbar::StatusItem;
use crate::workbench::{TIMER_USER_BASE, Workbench};
use ferrum_gfx::{Cx, Point};
use ferrum_workspace::git::net::{Cancel, NetErrorKind, NetOp, NetOutcome};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// The spinner of a running operation (re-armed while one runs, never otherwise).
pub const TIMER_SPIN: u64 = TIMER_USER_BASE + 0x5C10;
/// The autofetch timer (armed only while `git.autofetch` is on, see the module docs).
pub const TIMER_AUTOFETCH: u64 = TIMER_USER_BASE + 0x5C11;
const SPIN_EVERY: Duration = Duration::from_millis(125);
/// A running operation gets its progress notification (with Cancel) after this long.
pub const PROGRESS_TOAST_AFTER: Duration = Duration::from_secs(2);
const PROGRESS_KEY: &str = "git.net.progress";
const ERROR_KEY: &str = "git.net.error";
/// The status bar item's id.
pub const STATUS_ID: &str = "status.scm.sync";
const CAP: &str = ferrum_remote::version::CAP_GIT_SYNC;

/// Network-operation state of the window (part of [`ScmShared`]).
#[derive(Default)]
pub struct NetState {
    pub running: Option<NetRun>,
    next_id: u64,
    /// Spinner step (12 a turn).
    pub spin: u8,
    spin_armed: bool,
    /// The period the autofetch timer is armed with.
    autofetch_armed: Option<Duration>,
    /// Operations started (dump-state).
    pub started: u64,
    /// Automatic fetches started.
    pub autofetches: u64,
    /// The last outcome (dump-state).
    pub last: Option<Value>,
}

pub struct NetRun {
    pub id: u64,
    pub op: NetOp,
    /// Autofetch: no spinner, no progress, errors only logged.
    pub silent: bool,
    started: Instant,
    /// Local operations: kills the git process tree.
    pub(super) cancel: Option<Cancel>,
    toast: bool,
    branch: Option<String>,
}

fn shared_of(wb: &mut Workbench) -> Option<Shared> {
    crate::workbench::views::with_sidebar_of::<super::view::ScmView, _>(wb, SCM_VIEW_ID, |v, _| v.shared())
}

/// Is `host` able to run network operations (a WSL server needs `git-sync`)?
fn host_can_sync(wb: &Workbench) -> bool {
    match wb.workspace.as_ref() {
        Some(ws) if ws.git.is_remote() => wb.host.conn().is_some_and(|c| c.server_has(CAP)),
        Some(_) => true,
        None => false,
    }
}

/// Why sync commands cannot run now (`None`: they can).
fn blocked(wb: &Workbench, sh: &ScmShared) -> Option<&'static str> {
    if wb.workspace.is_none() || sh.state.is_none() {
        return Some("The open folder is not a Git repository.");
    }
    if wb.host.offline().is_some() {
        return Some("Git: the remote host is not connected.");
    }
    if !sh.trusted {
        return Some("Git: Pull, Push and Sync are not available in Restricted Mode. Trust the folder to use them.");
    }
    if !host_can_sync(wb) {
        return Some("The Ferrum server in WSL is too old to sync: reconnect to update it, or run git in the terminal.");
    }
    None
}

// ---------------------------------------------------------------------------------- status

/// VS Code's `syncLabel`: `{behind}↓ {ahead}↑` when either is non-zero.
pub fn sync_label(ahead: u32, behind: u32) -> String {
    if ahead == 0 && behind == 0 { String::new() } else { format!("{behind}\u{2193} {ahead}\u{2191}") }
}

/// VS Code's `syncTooltip`.
pub fn sync_tooltip(ahead: u32, behind: u32, upstream: &str) -> String {
    match (ahead, behind) {
        (0, 0) => "Synchronize Changes".into(),
        (0, b) => format!("Pull {b} commits from {upstream}"),
        (a, 0) => format!("Push {a} commits to {upstream}"),
        (a, b) => format!("Pull {b} and push {a} commits between {upstream}"),
    }
}

/// The Synchronize Changes / Publish Branch item (`None`: no item).
pub fn status_item(wb: &Workbench, sh: &ScmShared) -> Option<StatusItem> {
    if wb.workspace.is_none() || wb.host.offline().is_some() || !sh.trusted || !host_can_sync(wb) {
        return None;
    }
    let st = sh.state.as_ref()?;
    let b = &st.branch;
    // Right of the branch item (100).
    let base = |text: String| StatusItem::new(STATUS_ID, text).left(99);
    if sh.net.running.as_ref().is_some_and(|r| !r.silent) {
        return Some(base(sync_label(b.ahead, b.behind)).icon(Icon::Sync(sh.net.spin)).tooltip("Synchronizing Changes..."));
    }
    if b.detached || b.name.is_none() || b.oid.is_none() {
        return None;
    }
    match &b.upstream {
        Some(up) => Some(
            base(sync_label(b.ahead, b.behind)).icon(Icon::Sync(0)).command("git.sync").tooltip(&sync_tooltip(b.ahead, b.behind, up)),
        ),
        None if !b.remotes.is_empty() => Some(base(String::new()).icon(Icon::CloudUpload).command("git.publish").tooltip("Publish Branch")),
        None => None,
    }
}

/// Set or remove the item (called from `scm::decorate_status`, before each paint).
pub fn decorate_status(wb: &mut Workbench) {
    let item = shared_of(wb).and_then(|sh| status_item(wb, &sh.borrow()));
    match item {
        Some(it) => wb.status.set(it),
        None => wb.status.remove(STATUS_ID),
    }
}

/// The action button under the commit box when nothing is to be committed (VS Code's
/// `getPublishBranchActionButton` / `getSyncChangesActionButton`, `git.showActionButton`):
/// (label, icon, command, enabled).
pub fn action_button(wb: &Workbench, sh: &ScmShared) -> Option<(String, Icon, &'static str, bool)> {
    if !sh.trusted || wb.host.offline().is_some() || !host_can_sync(wb) {
        return None;
    }
    let st = sh.state.as_ref()?;
    let b = &st.branch;
    if b.detached || b.name.is_none() || b.oid.is_none() {
        return None;
    }
    let show = wb.settings.value("git.showActionButton");
    let on = |k: &str| show.get(k).and_then(Value::as_bool).unwrap_or(true);
    let running = sh.net.running.as_ref().is_some_and(|r| !r.silent);
    let icon = if running { Icon::Sync(sh.net.spin) } else { Icon::Sync(0) };
    match &b.upstream {
        None if !b.remotes.is_empty() && on("publish") => Some(("Publish Branch".into(), Icon::CloudUpload, "git.publish", !running)),
        Some(_) if (b.ahead > 0 || b.behind > 0) && on("sync") => {
            let mut label = "Sync Changes".to_string();
            if b.behind > 0 {
                label.push_str(&format!(" {}\u{2193}", b.behind));
            }
            if b.ahead > 0 {
                label.push_str(&format!(" {}\u{2191}", b.ahead));
            }
            Some((label, icon, "git.sync", !running))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------------- running

fn progress_title(op: &NetOp) -> &'static str {
    match op {
        NetOp::Sync { .. } => "Synchronizing Changes...",
        NetOp::Pull { .. } => "Pulling...",
        NetOp::Push => "Pushing...",
        NetOp::Fetch => "Fetching...",
        NetOp::Publish { .. } => "Publishing Branch...",
    }
}

/// Start `op` (one at a time; a second request while one runs is ignored, like VS Code's
/// disabled item). Locally on a worker thread, remotely on the server.
fn start(wb: &mut Workbench, cx: &mut Cx, shared: &Shared, op: NetOp, silent: bool) {
    let mut sh = shared.borrow_mut();
    if sh.net.running.is_some() {
        return;
    }
    sh.net.next_id += 1;
    let id = sh.net.next_id;
    let branch = sh.state.as_ref().and_then(|s| s.branch.name.clone());
    let mut cancel = None;
    if let Some(g) = wb.workspace.as_ref().and_then(|w| w.git.remote_service()) {
        g.net(id, &op);
    } else {
        let Some((root, trusted)) = sh.root_and_trust() else { return };
        let c = Cancel::new();
        cancel = Some(c.clone());
        let op2 = op.clone();
        sh.jobs.spawn("net", move || super::jobs::JobResult::Net { id, outcome: ferrum_workspace::git::net::run(&root, &op2, trusted, &c) });
    }
    log::info!("git: {} started{}", progress_title(&op), if silent { " (autofetch)" } else { "" });
    sh.net.started += 1;
    if silent {
        sh.net.autofetches += 1;
    }
    sh.net.running = Some(NetRun { id, op, silent, started: Instant::now(), cancel, toast: false, branch });
    if !silent && !sh.net.spin_armed {
        sh.net.spin_armed = true;
        wb.timers.request(cx, SPIN_EVERY, TIMER_SPIN);
    }
    drop(sh);
    wb.toasts.dismiss_key(ERROR_KEY);
    cx.request_redraw();
}

/// Cancel the running operation (the progress notification's Cancel).
fn cancel(wb: &mut Workbench, shared: &Shared) {
    let sh = shared.borrow();
    let Some(r) = sh.net.running.as_ref() else { return };
    match &r.cancel {
        Some(c) => c.cancel(),
        None => {
            if let Some(g) = wb.workspace.as_ref().and_then(|w| w.git.remote_service()) {
                g.cancel_net(r.id);
            }
        }
    }
    drop(sh);
    wb.toasts.dismiss_key(PROGRESS_KEY);
}

/// A network operation ended (local job or the server's answer).
pub fn finished(wb: &mut Workbench, cx: &mut Cx, shared: &Shared, id: u64, outcome: NetOutcome) {
    super::gitlog::append(outcome.log.iter().cloned());
    let run = {
        let mut sh = shared.borrow_mut();
        match sh.net.running.as_ref() {
            Some(r) if r.id == id => sh.net.running.take(),
            _ => None,
        }
    };
    let Some(run) = run else { return };
    wb.toasts.dismiss_key(PROGRESS_KEY);
    if let Some(ws) = wb.workspace.as_ref() {
        ws.git.refresh();
    }
    if matches!(run.op, NetOp::Pull { .. } | NetOp::Sync { .. })
        && let Some(root) = wb.workspace.as_ref().and_then(|w| w.local_root())
    {
        // Files the pull removed stay open as unsaved buffers (as after a checkout).
        wb.files_deleted(&root);
    }
    let kind = outcome.result.as_ref().err().map(|e| format!("{:?}", e.kind));
    shared.borrow_mut().net.last = Some(json!({
        "op": format!("{:?}", run.op), "ok": outcome.result.is_ok(), "error": kind,
        "message": outcome.result.as_ref().err().map(|e| e.message.clone()),
        "url": outcome.result.as_ref().err().and_then(|e| e.url.clone()),
        "silent": run.silent, "ms": run.started.elapsed().as_millis() as u64,
    }));
    cx.request_redraw();
    let Err(e) = outcome.result else { return };
    log::warn!("git: {} failed: {}", progress_title(&run.op), e.message);
    if run.silent || e.kind == NetErrorKind::Cancelled {
        if run.silent {
            super::gitlog::append([format!("Auto fetch failed: {}", e.message)]);
        }
        return;
    }
    let log_action = ToastAction::new("Open Git Log", "git.showOutput", Value::Null);
    let (level, actions) = match e.kind {
        NetErrorKind::Auth => (
            Level::Error,
            vec![ToastAction::new("Open in Terminal", "git.openInTerminal", json!({"command": run.op.terminal_command(run.branch.as_deref())})), log_action],
        ),
        NetErrorKind::Conflict => (Level::Warning, vec![ToastAction::new("Show Changes", "workbench.view.scm", Value::Null), log_action]),
        _ => (Level::Error, vec![log_action]),
    };
    wb.toasts.push_keyed(ERROR_KEY, level, &e.message, actions, true);
}

/// Spinner, progress notification and autofetch (every wake; cheap when idle). Returns
/// true when something visible changed.
pub fn tick(wb: &mut Workbench, cx: &mut Cx, shared: &Shared) -> bool {
    let mut redraw = false;
    let armed = |wb: &Workbench, id: u64| wb.timers.list.iter().any(|t| t.1 == id);
    // The spinner fired.
    let spin_fired = shared.borrow().net.spin_armed && !armed(wb, TIMER_SPIN);
    if spin_fired {
        let mut sh = shared.borrow_mut();
        sh.net.spin_armed = false;
        let mut toast = None;
        if let Some(r) = sh.net.running.as_mut().filter(|r| !r.silent) {
            if !r.toast && r.started.elapsed() >= PROGRESS_TOAST_AFTER {
                r.toast = true;
                toast = Some(progress_title(&r.op));
            }
            sh.net.spin = (sh.net.spin + 1) % 12;
            sh.net.spin_armed = true;
            wb.timers.request(cx, SPIN_EVERY, TIMER_SPIN);
            redraw = true;
        }
        drop(sh);
        if let Some(t) = toast {
            wb.toasts.push_keyed(
                PROGRESS_KEY,
                Level::Info,
                &format!("Git: {t}"),
                vec![ToastAction::new("Cancel", "git.cancelSync", Value::Null)],
                true,
            );
        }
    }
    // Autofetch.
    let desired = autofetch_period(wb, &shared.borrow());
    let fired = {
        let sh = shared.borrow();
        sh.net.autofetch_armed.is_some() && !armed(wb, TIMER_AUTOFETCH)
    };
    if fired {
        shared.borrow_mut().net.autofetch_armed = None;
        if desired.is_some() && shared.borrow().net.running.is_none() {
            start(wb, cx, shared, NetOp::Fetch, true);
        }
    }
    let now = shared.borrow().net.autofetch_armed;
    match (desired, now) {
        (Some(p), a) if a != Some(p) => {
            wb.timers.request(cx, p, TIMER_AUTOFETCH);
            shared.borrow_mut().net.autofetch_armed = Some(p);
        }
        (None, Some(_)) => {
            wb.timers.cancel(cx, TIMER_AUTOFETCH);
            shared.borrow_mut().net.autofetch_armed = None;
        }
        _ => {}
    }
    redraw
}

/// The autofetch period when autofetch should be armed (`git.autofetch` on — `true` or
/// VS Code's `"all"` —, a trusted repository on a reachable host that can sync).
fn autofetch_period(wb: &Workbench, sh: &ScmShared) -> Option<Duration> {
    let on = match wb.settings.value("git.autofetch") {
        Value::Bool(b) => b,
        Value::String(s) => s == "all",
        _ => false,
    };
    if !on || sh.state.is_none() || !sh.trusted || wb.host.offline().is_some() || !host_can_sync(wb) {
        return None;
    }
    let p = wb.settings.value("git.autofetchPeriod").as_f64().filter(|p| p.is_finite() && *p > 0.0).unwrap_or(180.0);
    Some(Duration::from_secs_f64(p.min(86_400.0)))
}

pub fn dump(sh: &ScmShared) -> Value {
    json!({
        "running": sh.net.running.as_ref().map(|r| json!({"op": format!("{:?}", r.op), "silent": r.silent, "toast": r.toast})),
        "started": sh.net.started,
        "autofetches": sh.net.autofetches,
        "autofetchArmedMs": sh.net.autofetch_armed.map(|d| d.as_millis() as u64),
        "spinArmed": sh.net.spin_armed,
        "spin": sh.net.spin,
        "last": sh.net.last,
    })
}

// ---------------------------------------------------------------------------------- commands

fn warn(wb: &mut Workbench, msg: &str) {
    wb.notify(Level::Warning, msg);
}

/// (branch name, upstream, remotes, detached)
fn head(sh: &ScmShared) -> (Option<String>, Option<String>, Vec<String>) {
    let b = sh.state.as_ref().map(|s| s.branch.clone()).unwrap_or_default();
    let name = if b.detached { None } else { b.name };
    (name, b.upstream, b.remotes)
}

fn guard(wb: &mut Workbench, shared: &Shared) -> bool {
    let why = blocked(wb, &shared.borrow());
    if let Some(w) = why {
        wb.notify(Level::Info, w);
        return false;
    }
    // One operation at a time (VS Code disables the item meanwhile).
    shared.borrow().net.running.is_none()
}

fn sync_cmd(wb: &mut Workbench, cx: &mut Cx, shared: &Shared) {
    if !guard(wb, shared) {
        return;
    }
    let (name, upstream, _) = head(&shared.borrow());
    if name.is_none() {
        return warn(wb, "Please check out a branch to sync with a remote.");
    }
    let Some(up) = upstream else {
        // VS Code: a branch without an upstream is pushed, which offers to publish it.
        return push_cmd(wb, cx, shared);
    };
    let rebase = wb.settings.get_bool("git.rebaseWhenSync");
    if !wb.settings.get_bool("git.confirmSync") {
        return start(wb, cx, shared, NetOp::Sync { rebase }, false);
    }
    let sh = shared.clone();
    let message = format!("This action will pull and push commits from and to '{}'.", crate::pathfmt::escape(&up));
    // Cancel is the default; OK needs the deliberate focus move (modal rules).
    wb.show_modal(Modal::new(&message, "", &["OK", "OK, Don't Show Again", "Cancel"], 2, move |wb, cx, c| {
        if c == 1
            && let Err(e) = wb.settings.set_user("git.confirmSync", Value::Bool(false))
        {
            wb.notify(Level::Error, &format!("Could not save settings: {e:#}"));
        }
        if c <= 1 {
            start(wb, cx, &sh, NetOp::Sync { rebase }, false);
        }
    }));
    cx.request_redraw();
}

fn pull_cmd(wb: &mut Workbench, cx: &mut Cx, shared: &Shared, rebase: bool) {
    if !guard(wb, shared) {
        return;
    }
    let (_, upstream, remotes) = head(&shared.borrow());
    if upstream.is_none() && remotes.is_empty() {
        return warn(wb, "Your repository has no remotes configured to pull from.");
    }
    start(wb, cx, shared, NetOp::Pull { rebase }, false);
}

fn push_cmd(wb: &mut Workbench, cx: &mut Cx, shared: &Shared) {
    if !guard(wb, shared) {
        return;
    }
    let (name, upstream, remotes) = head(&shared.borrow());
    let Some(name) = name else {
        return warn(wb, "Please check out a branch to push to a remote.");
    };
    if upstream.is_some() {
        return start(wb, cx, shared, NetOp::Push, false);
    }
    if remotes.is_empty() {
        return warn(wb, "Your repository has no remotes configured to push to.");
    }
    let sh = shared.clone();
    let message = format!("The branch '{}' has no remote branch. Would you like to publish this branch?", crate::pathfmt::escape(&name));
    wb.show_modal(Modal::new(&message, "", &["OK", "Cancel"], 1, move |wb, cx, c| {
        if c == 0 {
            publish_cmd(wb, cx, &sh);
        }
    }));
    cx.request_redraw();
}

fn fetch_cmd(wb: &mut Workbench, cx: &mut Cx, shared: &Shared) {
    if !guard(wb, shared) {
        return;
    }
    let (_, upstream, remotes) = head(&shared.borrow());
    if upstream.is_none() && remotes.is_empty() {
        return warn(wb, "This repository has no remotes configured to fetch from.");
    }
    start(wb, cx, shared, NetOp::Fetch, false);
}

fn publish_cmd(wb: &mut Workbench, cx: &mut Cx, shared: &Shared) {
    if !guard(wb, shared) {
        return;
    }
    let (name, _, remotes) = head(&shared.borrow());
    let Some(name) = name else {
        return warn(wb, "Please check out a branch to publish it.");
    };
    match remotes.len() {
        0 => warn(wb, "Your repository has no remotes configured to publish to."),
        1 => start(wb, cx, shared, NetOp::Publish { remote: remotes[0].clone() }, false),
        _ => {
            let items = remotes.iter().map(|r| QuickItem { label: r.clone(), id: r.clone(), ..Default::default() }).collect();
            let sh = shared.clone();
            quick_input::open_pick(wb, &format!("Pick a remote to publish the branch '{name}' to:"), items, move |wb, cx, it| {
                start(wb, cx, &sh, NetOp::Publish { remote: it.id.clone() }, false);
            });
        }
    }
}

/// The "Pull, Push" submenu of the Source Control view's "..." menu (VS Code's
/// `git.pullpush` submenu).
pub fn pull_push_entries() -> Vec<MenuEntry> {
    vec![
        MenuEntry::item("Sync", "git.sync"),
        MenuEntry::Separator,
        MenuEntry::item("Pull", "git.pull"),
        MenuEntry::item("Pull (Rebase)", "git.pullRebase"),
        MenuEntry::Separator,
        MenuEntry::item("Push", "git.push"),
        MenuEntry::Separator,
        MenuEntry::item("Fetch", "git.fetch"),
    ]
}

/// The Source Control view's "..." (More Actions) menu, opened at `pos`.
pub fn more_actions_entries(pos: Point) -> Vec<MenuEntry> {
    let sub = MenuEntry::Item {
        label: "Pull, Push".into(),
        command: "git.showPullPushMenu".into(),
        args: json!({"x": pos.x + 224.0, "y": pos.y + 150.0}),
        // The submenu arrow, where a keybinding would be.
        key: Some("\u{203A}".into()),
    };
    vec![
        MenuEntry::item("Pull", "git.pull"),
        MenuEntry::item("Push", "git.push"),
        MenuEntry::item("Checkout to...", "git.checkout"),
        MenuEntry::item("Fetch", "git.fetch"),
        MenuEntry::Separator,
        MenuEntry::item("Commit", "git.commit"),
        sub,
        MenuEntry::item("Create Branch...", "git.branch"),
        MenuEntry::Separator,
        MenuEntry::item("Show Git Output", "git.showOutput"),
    ]
}

type Handler = dyn Fn(&mut Workbench, &mut Cx, &Shared);

pub fn register_commands(wb: &mut Workbench, shared: &Shared) {
    let reg = |wb: &mut Workbench, id: &str, title: &str, f: Box<Handler>| {
        let sh = shared.clone();
        wb.commands.register(Command::new(id, title, move |wb, cx, _| f(wb, cx, &sh)).category("Git"));
    };
    reg(wb, "git.sync", "Sync", Box::new(sync_cmd));
    reg(wb, "git.pull", "Pull", Box::new(|wb, cx, sh| pull_cmd(wb, cx, sh, false)));
    reg(wb, "git.pullRebase", "Pull (Rebase)", Box::new(|wb, cx, sh| pull_cmd(wb, cx, sh, true)));
    reg(wb, "git.push", "Push", Box::new(push_cmd));
    reg(wb, "git.fetch", "Fetch", Box::new(fetch_cmd));
    reg(wb, "git.publish", "Publish Branch", Box::new(publish_cmd));
    wb.commands.register(
        Command::new("git.showOutput", "Show Git Output", |wb, cx, _| crate::output::show_channel(wb, cx, crate::output::Channel::Git)).category("Git"),
    );
    wb.commands.register(
        Command::new("ferrum.output.showChannel", "Show Output Channel", |wb, cx, a| {
            let ch = if a.get("channel").and_then(Value::as_str) == Some("git") { crate::output::Channel::Git } else { crate::output::Channel::Window };
            crate::output::show_channel(wb, cx, ch);
        })
        .hidden(),
    );
    let sh = shared.clone();
    wb.commands.register(Command::new("git.cancelSync", "Cancel", move |wb, _cx, _| cancel(wb, &sh)).hidden());
    wb.commands.register(
        Command::new("git.openInTerminal", "Open in Terminal", |wb, cx, a| {
            // Typed, never run: the user reads it and presses Enter.
            let Some(text) = a.get("command").and_then(Value::as_str) else { return };
            if !text.starts_with("git ") || text.chars().any(char::is_control) {
                return;
            }
            crate::terminal::type_in_new_terminal(wb, cx, text);
        })
        .hidden(),
    );
    wb.commands.register(
        Command::new("git.showPullPushMenu", "Pull, Push", |wb, cx, a| {
            let x = a.get("x").and_then(Value::as_f64).unwrap_or(200.0) as f32;
            let y = a.get("y").and_then(Value::as_f64).unwrap_or(100.0) as f32;
            wb.open_context_menu(Point::new(x, y), pull_push_entries());
            cx.request_redraw();
        })
        .hidden(),
    );
}
