//! A guest window: `Host::Remote` with authority
//! `collab+<session>`. The join (dial the link's addresses, Noise handshake, the host's
//! decision) runs on `ferrum_collab::net::dialer`'s thread; once admitted, the window's
//! connection is `Connection::over_stream` on the secure stream, so `Hello` / `Welcome`,
//! the explorer, Ctrl+P and search are the existing remote code. Documents come through
//! [`super::docs`]; the roster and the session's end through the session channel here.
//!
//! A guest window is always restricted: no trust prompt, no workspace settings, no tasks,
//! language servers, git or agents for it (they need capabilities the host does not
//! announce), no journal, session or recent-folder entry.

use crate::host::ui::HostTarget;
use crate::host::{Authority, Phase as HostPhase};
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use crossbeam_channel::Receiver;
use ferrum_collab::invite::{HostAddr, Invite};
use ferrum_collab::net::admit::{JoinRequest, ResumeToken};
use ferrum_collab::net::dialer::{Join, JoinConfig, JoinError, JoinEvent};
use ferrum_collab::net::ssh::SshRoute;
use ferrum_gfx::Cx;
use ferrum_remote::{CollabChannel, Connection, Msg, RemotePath, msg_types as msg};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

pub const TOAST_PROGRESS: &str = "collab.joining";
pub const TOAST_BANNER: &str = "collab.disconnected";
pub const TOAST_FAILED: &str = "collab.joinFailed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Resolving the link's addresses, connecting, handshaking.
    Joining,
    /// The encrypted connection exists; the host decides (the security code is shown).
    Waiting,
    Connected,
    /// The connection is gone; documents stay, read-only.
    Disconnected,
    /// The host ended the session (or removed this guest).
    Ended,
    /// The join failed (refused, unreachable, rejected).
    Failed,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Phase::Joining => "joining",
            Phase::Waiting => "waiting",
            Phase::Connected => "connected",
            Phase::Disconnected => "disconnected",
            Phase::Ended => "ended",
            Phase::Failed => "failed",
        }
    }
}

pub struct GuestSession {
    /// The link as parsed (the secret inside; never dumped or logged).
    invite: Invite,
    pub phase: Phase,
    join: Option<Join>,
    resolving: Option<Receiver<Vec<SocketAddr>>>,
    pub security_code: Option<u32>,
    pub you: u8,
    pub host_name: String,
    pub participants: Vec<msg::ParticipantW>,
    pub read_only: bool,
    session: Option<CollabChannel>,
    /// The name this guest asked to join with.
    pub name: String,
    pub error: Option<String>,
    /// The host's resume token from the last admission (single use; never dumped or
    /// logged): a rejoin within the host's window needs no new approval.
    resume: Option<ResumeToken>,
    /// This attempt is a rejoin of a window that was connected (its documents stay).
    rejoining: bool,
    /// The rejoin came back as the same participant: documents resume (`DocResume`)
    /// instead of loading again.
    pub resumed: bool,
    /// Join through `ssh -W` to this destination (the link's `ssh`, or `joinSsh`'s answer).
    pub ssh: Option<String>,
    /// The ssh sign-in in the terminal ran for this attempt (a second "needs the user" is a
    /// failure, as for an SSH remote).
    signed_in: bool,
    /// The user named the ssh destination here (`joinSsh`) or agreed to sign in to the one
    /// a link named: no prompt before the terminal sign-in.
    pub ssh_trusted: bool,
    /// A sign-in waiting for that agreement (ssh's reason).
    sign_in_pending: Option<String>,
}

impl GuestSession {
    pub fn folder(&self) -> &str {
        &self.invite.name
    }

    /// The session channel, once connected.
    pub fn session_channel(&self) -> Option<&CollabChannel> {
        self.session.as_ref()
    }
}

fn session_hex(inv: &Invite) -> String {
    inv.session.0.iter().map(|b| format!("{b:02x}")).collect()
}

/// `ferrum.collab.join` / `--join <link>`. A window with a folder or unsaved documents
/// joins in a new window; an empty window joins in place.
pub fn start_join(wb: &mut Workbench, cx: &mut Cx, link: &str) {
    start_join_via(wb, cx, link, None)
}

/// `ferrum.collab.joinSsh`: the same, through `ssh -W` to `dest`. The link's
/// own `ssh` field does the same without asking.
pub fn start_join_via(wb: &mut Workbench, cx: &mut Cx, link: &str, ssh: Option<&str>) {
    // Before the link is looked at: nothing of it is parsed or kept.
    if super::refused_off(wb, "start_join_via") {
        return;
    }
    let mut invite = match Invite::parse(link) {
        Ok(i) => i,
        Err(e) => {
            wb.notify(Level::Error, &e.to_string());
            return;
        }
    };
    if let Some(d) = ssh {
        if !ferrum_remote::launcher::valid_ssh_destination(d) {
            wb.notify(Level::Error, &format!("'{d}' is not a host name Ferrum passes to ssh."));
            return;
        }
        invite.ssh = Some(d.to_string());
    }
    if wb.collab.host.is_some() {
        wb.notify(Level::Info, "Stop your collaboration session before joining another one.");
        return;
    }
    let busy = wb.workspace.is_some() || wb.docs.iter().any(|d| d.is_dirty()) || wb.collab.guest.is_some();
    if busy {
        // (A link with its own `ssh` field carries the route; `joinSsh`'s answer is put into
        // the link the new window gets.)
        new_window(wb, &invite.to_link());
        return;
    }
    join_here(wb, cx, invite);
    if ssh.is_some()
        && let Some(g) = wb.collab.guest.as_mut()
    {
        g.ssh_trusted = true;
    }
}

/// The new window that joins: `--join -`, the link written to its stdin, never on its
/// command line, which other users of the machine can read.
pub fn join_command(exe: std::path::PathBuf) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--join").arg("-").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    cmd
}

fn new_window(wb: &mut Workbench, link: &str) {
    // a scripted run (headless or windowed) only records it
    if crate::commands::workbench_cmds::records_new_windows(wb.headless, wb.commands.test_mode) {
        wb.new_windows_requested += 1;
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return wb.notify(Level::Error, &format!("Could not open a new window: {e}")),
    };
    let mut cmd = join_command(exe);
    match ferrum_platform::process::spawn_detached(&mut cmd) {
        Ok(mut child) => {
            let stdin = child.stdin.take();
            let link = format!("{link}\n");
            let _ = std::thread::Builder::new().name("new-window-reap".into()).spawn(move || {
                if let Some(mut s) = stdin {
                    use std::io::Write;
                    let _ = s.write_all(link.as_bytes());
                }
                let _ = child.wait();
            });
        }
        Err(e) => wb.notify(Level::Error, &format!("Could not open a new window: {e}")),
    }
}

fn join_here(wb: &mut Workbench, cx: &mut Cx, invite: Invite) {
    let folder = RemotePath::parse(&format!("/{}", invite.name)).ok();
    let authority = Authority::Collab(session_hex(&invite));
    wb.docs.collab = None;
    wb.collab.guest = None;
    wb.switch_host_now(cx, HostTarget::Remote(authority, folder));
    let name = super::user_name(wb);
    let shown = invite.name.clone();
    let ssh = invite.ssh.clone();
    wb.collab.guest = Some(Box::new(GuestSession {
        invite,
        phase: Phase::Joining,
        join: None,
        resolving: None,
        security_code: None,
        you: 0,
        host_name: String::new(),
        participants: Vec::new(),
        read_only: true,
        session: None,
        name,
        error: None,
        resume: None,
        rejoining: false,
        resumed: false,
        ssh,
        signed_in: false,
        ssh_trusted: false,
        sign_in_pending: None,
    }));
    // a guest window gives its agents no Vault hub
    crate::vault::hub::refresh_attachments(wb);

    begin(wb);
    wb.toasts.push_keyed(TOAST_PROGRESS, Level::Info, &format!("Joining collaboration session '{shown}'…"), vec![ToastAction::new("Cancel", "ferrum.collab.leave", Value::Null)], true);
    super::update_status(wb);
    cx.request_redraw();
}

/// Resolve the link's addresses off the UI thread, then dial.
pub(crate) fn begin(wb: &mut Workbench) {
    if super::refused_off(wb, "begin") {
        return;
    }
    let waker = wb.waker.clone();
    let Some(g) = wb.collab.guest.as_mut() else { return };
    g.phase = Phase::Joining;
    g.join = None;
    g.error = None;
    let port = g.invite.port;
    let addrs = g.invite.addrs.clone();
    let (tx, rx) = crossbeam_channel::bounded(1);
    g.resolving = Some(rx);
    let spawned = std::thread::Builder::new().name("collab-resolve".into()).spawn(move || {
        let mut out = Vec::new();
        for a in addrs {
            match a {
                HostAddr::V4(ip) => out.push(SocketAddr::new(IpAddr::V4(ip), port)),
                HostAddr::V6(ip) => out.push(SocketAddr::new(IpAddr::V6(ip), port)),
                HostAddr::Dns(d) => out.extend((d.as_str(), port).to_socket_addrs().map(|i| i.collect::<Vec<_>>()).unwrap_or_default()),
            }
        }
        let _ = tx.send(out);
        waker();
    });
    if spawned.is_err() {
        failed(wb, "Could not start joining (no thread).".into());
    }
}

/// Drive the join (called from the connection manager's wake). True when something changed.
pub fn poll_join(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let waker = wb.waker.clone();
    let Some(g) = wb.collab.guest.as_mut() else { return false };
    let mut changed = false;
    if let Some(addrs) = g.resolving.as_ref().and_then(|rx| rx.try_recv().ok()) {
        g.resolving = None;
        changed = true;
        let request = JoinRequest {
            proto: ferrum_remote::version::PROTOCOL_VERSION,
            min_compat: ferrum_remote::version::MIN_COMPATIBLE,
            version: env!("CARGO_PKG_VERSION").into(),
            name: g.name.clone(),
            // Single use: a token is presented once, whatever the answer.
            resume: if g.rejoining { g.resume.take() } else { None },
        };
        let cfg = JoinConfig { addrs, session: g.invite.session, secret: g.invite.secret.clone(), request, connect_timeout: Duration::from_secs(5), bind: None };
        match g.ssh.clone() {
            // The system ssh, `-W 127.0.0.1:<p> -- <dest>`.
            Some(dest) => match SshRoute::new(&dest, g.invite.port) {
                Ok(route) => {
                    log::info!("collab: joining through ssh to {dest}");
                    g.join = Some(Join::start_ssh(cfg, route, waker.clone()));
                }
                Err(e) => {
                    failed(wb, e);
                    super::update_status(wb);
                    cx.request_redraw();
                    return true;
                }
            },
            None => g.join = Some(Join::start(cfg, waker.clone())),
        }
    }
    let events = g.join.as_ref().map(Join::poll).unwrap_or_default();
    for ev in events {
        changed = true;
        match ev {
            JoinEvent::Connected { security_code, .. } => {
                let Some(g) = wb.collab.guest.as_mut() else { break };
                g.phase = Phase::Waiting;
                g.security_code = Some(security_code);
                let text = format!("Waiting for the host to accept… Security code: {}", super::session::code_text(security_code));
                wb.toasts.push_keyed(TOAST_PROGRESS, Level::Info, &text, vec![ToastAction::new("Cancel", "ferrum.collab.leave", Value::Null)], true);
            }
            JoinEvent::Accepted(j) => {
                let Some(g) = wb.collab.guest.as_mut() else { break };
                g.join = None;
                g.resume = Some(j.resume);
                g.resumed = g.rejoining && j.participant == g.you;
                if g.rejoining && !g.resumed {
                    // Admitted again by the host's approval: a new participant (its old
                    // self leaves the roster without a "left" notice).
                    let old = g.you;
                    g.participants.retain(|p| p.id != old);
                }
                g.you = j.participant;
                g.host_name = ferrum_collab::presence::sanitize_name(&j.host_name, 64);
                let label = format!("Collaboration: {}", g.host_name);
                log::info!("collab: admitted as participant {} by {}", j.participant, j.peer);
                let host_name = g.host_name.clone();
                match Connection::over_stream(j.reader, j.writer, waker.clone(), &label) {
                    Ok(c) => {
                        if let Some(r) = wb.host.remote_mut() {
                            r.distro = host_name;
                            r.conn = Some(c);
                            r.phase = HostPhase::Connecting;
                        }
                    }
                    Err(e) => failed(wb, format!("Could not start the connection: {e}")),
                }
            }
            JoinEvent::Failed(JoinError::SshSignIn(why)) => sign_in(wb, cx, why),
            JoinEvent::Failed(e) => {
                let text = e.to_string();
                if e == JoinError::Cancelled {
                    continue;
                }
                failed(wb, text);
            }
        }
    }
    if changed {
        super::update_status(wb);
        cx.request_redraw();
    }
    changed
}

/// ssh needs the user: the same sign-in in
/// the integrated terminal as an SSH remote's; when it ends well the join starts again
/// through the control master it left ([`signed_in`]).
fn sign_in(wb: &mut Workbench, cx: &mut Cx, why: String) {
    let Some(g) = wb.collab.guest.as_mut() else { return };
    g.join = None;
    // A destination only the link named: ask before ssh may prompt for a password or a key
    // there (a hostile link's server could otherwise phish a password, and
    // its banner text decides that a sign-in is needed).
    if !g.ssh_trusted && !g.signed_in {
        let dest = g.ssh.clone().unwrap_or_default();
        g.sign_in_pending = Some(why);
        let text = format!("The link joins through ssh to '{dest}', and ssh needs you to sign in there. Sign in only if you expected this host.");
        wb.toasts.push_keyed(
            TOAST_PROGRESS,
            Level::Warning,
            &text,
            vec![ToastAction::new("Sign In", "ferrum.collab.sshSignIn", Value::Null), ToastAction::new("Cancel", "ferrum.collab.leave", Value::Null)],
            true,
        );
        super::update_status(wb);
        return;
    }
    let (Some(dest), false) = (g.ssh.clone(), g.signed_in) else {
        let dest = g.ssh.clone().unwrap_or_default();
        return failed(wb, format!("ssh still needs interaction after signing in to {dest} ({why}); set up key authentication, then Retry."));
    };
    let cmd = SshRoute::new(&dest, g.invite.port).and_then(|r| r.sign_in_command());
    let (program, args) = match cmd {
        Ok(c) => c,
        Err(e) => return failed(wb, e),
    };
    if let Some(r) = wb.host.remote_mut() {
        r.phase = HostPhase::SigningIn(why.clone());
    }
    log::info!("collab: ssh to {dest} needs the user ({why}): signing in in the terminal");
    crate::host::connect::start_sign_in(wb, cx, &format!("SSH: {dest}"), program, args, &why);
    super::update_status(wb);
}

/// `ferrum.collab.sshSignIn`: the user agreed to sign in to the destination the link named.
pub fn confirm_sign_in(wb: &mut Workbench, cx: &mut Cx) {
    let Some(g) = wb.collab.guest.as_mut() else { return };
    let Some(why) = g.sign_in_pending.take() else { return };
    g.ssh_trusted = true;
    sign_in(wb, cx, why);
}

/// The terminal sign-in ended (from `host::connect::task_exited`): join again (through the
/// control master it left), or fail.
pub fn signed_in(wb: &mut Workbench, code: Option<i32>) {
    let Some(g) = wb.collab.guest.as_mut() else { return };
    if code == Some(0) {
        g.signed_in = true;
        if let Some(r) = wb.host.remote_mut() {
            r.phase = HostPhase::Connecting;
        }
        log::info!("collab: ssh sign-in done; joining again");
        begin(wb);
    } else {
        let why = match code {
            Some(c) => format!("the ssh sign-in in the terminal ended with code {c}"),
            None => "the ssh sign-in terminal was closed".into(),
        };
        failed(wb, why);
    }
    super::update_status(wb);
}

fn failed(wb: &mut Workbench, text: String) {
    log::info!("collab: joining failed: {text}");
    if let Some(g) = wb.collab.guest.as_mut() {
        g.phase = Phase::Failed;
        g.join = None;
        g.error = Some(text.clone());
    }
    if let Some(r) = wb.host.remote_mut() {
        r.phase = HostPhase::Failed(text.clone());
    }
    wb.toasts.dismiss_key(TOAST_PROGRESS);
    let rejected = text == "The host did not accept your request to join." || text == "The host removed you from the collaboration session.";
    let mut actions = Vec::new();
    if !rejected {
        actions.push(ToastAction::new("Retry", "ferrum.collab.retryJoin", Value::Null));
        actions.push(ToastAction::new("Show Log", "workbench.action.output.show", Value::Null));
    }
    actions.push(ToastAction::new("Close", "ferrum.collab.leave", Value::Null));
    wb.toasts.push_keyed(TOAST_FAILED, Level::Error, &text, actions, true);
    wb.update_builtin_status();
}

/// `ferrum.collab.retryJoin` (the failure's Retry; `rejoin` after a disconnect).
pub fn retry(wb: &mut Workbench, cx: &mut Cx) {
    if super::refused_off(wb, "retry") {
        return;
    }
    let Some(g) = wb.collab.guest.as_ref() else { return };
    if !matches!(g.phase, Phase::Failed | Phase::Disconnected) {
        return;
    }
    if g.phase == Phase::Disconnected && g.resume.is_some() {
        return rejoin(wb, cx);
    }
    let link = g.invite.to_link();
    wb.toasts.dismiss_key(TOAST_FAILED);
    wb.toasts.dismiss_key(TOAST_BANNER);
    // A new connection: the window starts over (documents are fetched again).
    match Invite::parse(&link) {
        Ok(inv) => join_here(wb, cx, inv),
        Err(e) => wb.notify(Level::Error, &e.to_string()),
    }
}

/// `ferrum.collab.rejoin` after a disconnect: dial again presenting the
/// resume token. The window, its tabs and its documents stay; within the host's window the
/// host lets it in without asking and the documents resume where they were.
fn rejoin(wb: &mut Workbench, cx: &mut Cx) {
    wb.toasts.dismiss_key(TOAST_FAILED);
    wb.toasts.dismiss_key(TOAST_BANNER);
    let Some(g) = wb.collab.guest.as_mut() else { return };
    g.rejoining = true;
    g.resumed = false;
    g.security_code = None;
    let shown = g.invite.name.clone();
    log::info!("collab: rejoining the session");
    begin(wb);
    wb.toasts.push_keyed(TOAST_PROGRESS, Level::Info, &format!("Rejoining collaboration session '{shown}'…"), vec![ToastAction::new("Cancel", "ferrum.collab.leave", Value::Null)], true);
    super::update_status(wb);
    cx.request_redraw();
}

/// The connection's `Welcome` arrived (from `host::connected`): the collaboration channels
/// open, documents come through them. After a rejoin the window's documents are attached to
/// the new channel: resumed (`DocResume`, their unconfirmed ops with it) when the host took
/// the token, loaded again otherwise.
pub fn connected(wb: &mut Workbench, conn: &Connection, ident: crate::docs::RemoteIdent) {
    let waker = wb.waker.clone();
    if !conn.server_has(ferrum_remote::version::CAP_COLLAB) {
        log::warn!("collab: the host does not announce the collaboration capability");
    }
    let chan = CollabChannel::open_docs(conn, waker.clone());
    let resumed = wb.collab.guest.as_ref().is_some_and(|g| g.resumed);
    if wb.docs.collab.is_some() {
        wb.docs.collab_reattach(chan, resumed, ident);
    } else {
        wb.docs.attach_collab(super::docs::CollabBackend::new(chan), ident);
    }
    if let Some(g) = wb.collab.guest.as_mut() {
        g.session = Some(CollabChannel::open_session(conn, waker));
        g.phase = Phase::Connected;
        if g.rejoining {
            g.rejoining = false;
            log::info!("collab: rejoined the session as participant {}{}", g.you, if g.resumed { " (resumed)" } else { "" });
        }
    }
    wb.toasts.dismiss_key(TOAST_PROGRESS);
    super::update_status(wb);
}

/// The connection broke (from `host::disconnected`).
pub fn disconnected(wb: &mut Workbench, reason: &str) {
    let Some(g) = wb.collab.guest.as_mut() else { return };
    if matches!(g.phase, Phase::Ended | Phase::Failed) {
        return;
    }
    g.phase = Phase::Disconnected;
    // The session channel stays: what arrived before the end (a `SessionEnded` the host
    // sent right before closing) is still read by the next wake.
    log::info!("collab: disconnected from the session: {reason}");
    wb.docs.collab_detach();
    wb.toasts.push_keyed(
        TOAST_BANNER,
        Level::Warning,
        "Disconnected from the collaboration session.",
        vec![ToastAction::new("Rejoin", "ferrum.collab.rejoin", Value::Null), ToastAction::new("Close", "ferrum.collab.leave", Value::Null)],
        true,
    );
    super::update_status(wb);
}

/// The session channel: the roster, the session's end, notices.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let msgs = match wb.collab.guest.as_ref().and_then(|g| g.session.as_ref()) {
        Some(s) => s.drain(),
        None => return false,
    };
    let changed = !msgs.is_empty();
    for m in msgs {
        match m {
            Msg::Roster(r) => {
                let Some(g) = wb.collab.guest.as_mut() else { break };
                g.you = r.you;
                g.read_only = r.participants.iter().find(|p| p.id == r.you).is_none_or(|p| p.role == msg::RoleW::ReadOnly);
                let joined: Vec<String> = r.participants.iter().filter(|p| p.id != r.you && p.id != 0 && !g.participants.iter().any(|q| q.id == p.id)).map(|p| p.name.clone()).collect();
                let left: Vec<String> = g.participants.iter().filter(|q| q.id != r.you && q.id != 0 && !r.participants.iter().any(|p| p.id == q.id)).map(|p| p.name.clone()).collect();
                let first = g.participants.is_empty();
                let gone: Vec<u8> = g.participants.iter().filter(|q| !r.participants.iter().any(|p| p.id == q.id)).map(|q| q.id).collect();
                g.participants = r.participants;
                for id in gone {
                    super::presence::forget(wb, id);
                }
                if first {
                    // A guest starts following the host on join.
                    super::follow::follow_host_on_join(wb, cx);
                } else {
                    for n in joined {
                        wb.notify(Level::Info, &format!("{} joined the collaboration session.", ferrum_collab::presence::sanitize_name(&n, 64)));
                    }
                    for n in left {
                        wb.notify(Level::Info, &format!("{} left the collaboration session.", ferrum_collab::presence::sanitize_name(&n, 64)));
                    }
                }
            }
            Msg::SessionEnded(e) => {
                ended(wb, cx, e.reason);
                return true;
            }
            Msg::Notice(n) => wb.notify(Level::Info, &ferrum_collab::presence::sanitize_name(&n.text, 200)),
            Msg::FocusRequested(f) => super::follow::focus_requested(wb, cx, f.from),
            _ => {}
        }
    }
    changed
}

/// The host ended the session (or removed this guest): back to an empty local window.
fn ended(wb: &mut Workbench, cx: &mut Cx, reason: u8) {
    let text = match reason {
        2 => "The host removed you from the collaboration session.",
        _ => "The host ended the collaboration session.",
    };
    if let Some(g) = wb.collab.guest.as_mut() {
        g.phase = Phase::Ended;
    }
    log::info!("collab: {text}");
    close_window(wb, cx, Phase::Ended);
    wb.notify(Level::Info, text);
}

/// `ferrum.collab.leave`: say `Leave`, then the window returns to an empty local window.
/// No prompt: a guest holds no unsaved work of its own.
pub fn leave(wb: &mut Workbench, cx: &mut Cx) {
    let Some(g) = wb.collab.guest.as_mut() else { return };
    if let Some(j) = g.join.take() {
        j.cancel();
    }
    if let Some(s) = g.session.as_ref() {
        s.send(Msg::Leave(msg::Leave {}));
    }
    log::info!("collab: left the session");
    close_window(wb, cx, Phase::Ended);
}

fn close_window(wb: &mut Workbench, cx: &mut Cx, last: Phase) {
    wb.collab.last_phase = Some(last.name());
    wb.toasts.dismiss_key(TOAST_PROGRESS);
    wb.toasts.dismiss_key(TOAST_BANNER);
    wb.toasts.dismiss_key(TOAST_FAILED);
    wb.docs.collab = None;
    wb.collab.guest = None;
    super::presence::reset(wb, Some(cx));
    if wb.host.is_collab() {
        wb.switch_host_now(cx, HostTarget::Local(None));
    }
    // no longer a guest: what the next Claude Code process is told follows
    crate::vault::hub::refresh_attachments(wb);
    super::update_status(wb);
}

/// `/collab` of a guest.
pub fn dump(wb: &Workbench, g: &GuestSession) -> Value {
    let traffic = wb.host.remote().and_then(|r| r.conn.as_ref()).map(Connection::traffic).unwrap_or((0, 0));
    json!({
        "role": "guest",
        "phase": g.phase.name(),
        "link": "<redacted>",
        "folder": g.folder(),
        "securityCode": g.security_code.map(super::session::code_text),
        "hostName": g.host_name,
        "you": g.you,
        "name": g.name,
        "readOnly": g.read_only,
        "error": g.error,
        "participants": g.participants.iter().map(|p| json!({"id": p.id, "name": p.name, "color": p.color, "role": format!("{:?}", p.role), "you": p.id == g.you, "agent": p.agent, "owner": p.owner})).collect::<Vec<_>>(),
        "docs": wb.docs.collab_dump(),
        "linkBytes": json!([traffic.0, traffic.1]),
        "convergenceFailures": wb.docs.collab.as_ref().map_or(0, |c| c.convergence_failures),
    })
}

/// A guest's document was resynchronised: its views follow the new text as
/// one whole-document edit, keep their cursors (clamped), and the guest is told what was
/// lost.
pub fn reloaded(wb: &mut Workbench, doc: crate::docs::DocId, old: (usize, ferrum_text::Point, (u32, u32)), lost: usize, undo_reset: bool) {
    let Some(d) = wb.docs.get(doc) else { return };
    let b = &d.buffer;
    let len = b.len_bytes();
    let edit = ferrum_text::TextEdit {
        start_byte: 0,
        old_end_byte: old.0,
        new_end_byte: len,
        start_point: ferrum_text::Point { row: 0, col: 0 },
        old_end_point: old.1,
        new_end_point: b.offset_to_point(len),
        start_lsp: (0, 0),
        old_end_lsp: old.2,
        // (A guest runs no language server; big documents spare the copy.)
        new_text: if len <= 1 << 20 { b.text() } else { String::new() },
    };
    let title = d.title();
    let kept: Vec<(usize, usize, ferrum_text::SelectionSet)> = wb
        .groups
        .iter()
        .enumerate()
        .flat_map(|(gi, g)| g.tabs.iter().enumerate().filter_map(move |(ti, t)| t.view().filter(|v| v.doc == doc).map(|v| (gi, ti, v.sels.clone()))))
        .collect();
    wb.notify_edit(doc, None, &[edit], crate::docs::bus::EditOrigin::Reload);
    if let Some(d) = wb.docs.get(doc) {
        for (gi, ti, sels) in kept {
            if let Some(v) = wb.groups.get_mut(gi).and_then(|g| g.tabs.get_mut(ti)).and_then(|t| t.view_mut()) {
                v.sels = sels;
                v.sels.clip(&d.buffer);
            }
        }
    }
    if lost > 0 || undo_reset {
        let mut text = format!("'{title}' was resynchronised with the host.");
        if lost > 0 {
            text.push_str(&format!(" {lost} of your recent changes were not applied."));
        }
        if undo_reset {
            text.push_str(" Your undo history for this file was reset.");
        }
        wb.notify(Level::Info, &text);
    }
}

/// "Loading 'big.log' from the host… 40 %", until the document is loaded.
pub fn progress(wb: &mut Workbench, doc: crate::docs::DocId, percent: Option<u8>) {
    let key = format!("collab.loading.{doc}");
    match percent {
        Some(p) => {
            let title = wb.docs.get(doc).map(|d| d.title()).unwrap_or_default();
            wb.toasts.push_keyed(&key, Level::Info, &format!("Loading '{title}' from the host… {p} %"), Vec::new(), false);
        }
        None => wb.toasts.dismiss_key(&key),
    }
}
