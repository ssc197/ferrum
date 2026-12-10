//! The host's side of a collaboration session, in
//! the host-to-guest direction, 6.4, 9).
//!
//! The listener and the admit threads run in `ferrum_collab::net`; the host decides with
//! the join card ([`super::ui`]). Each admitted guest gets a gateway (its link: the
//! explorer, Ctrl+P and search through the jail, its two collaboration channels) and one
//! sender thread, so everything that goes to that guest leaves in order (a snapshot
//! streamed by the thread is never overtaken by a later relay) and the UI thread never
//! waits for a slow guest. Shared documents are the host's own `Document`s (opened in the
//! background when no tab shows them), each with a `HostDoc` flushed at the end of every UI
//! turn. Guests are read-write or read-only (the host decides at approval and may change
//! it); a read-write guest's ops are integrated into the host's buffers as edits like any
//! other (views, syntax, language servers, journal, autosave), within these bounds:
//! at most 4 ms of integration per UI turn, a guest's unread input bounded by its
//! documents channel's window, its outbox by 32 MiB.
//!
//! a window whose host is a remote (WSL, SSH, a container) shares its folder too. Its
//! documents are its own remote documents (loads and two-phase saves through its server, as
//! without a session); the folder services relay to its connection
//! (`ferrum_collab::gateway::relay`), with the same jail on server paths; a guest's
//! `DocOpen` is checked by the server (step 4) on a short-lived thread before the document
//! opens.

use super::Counters;
use crate::docs::{DocId, LoadState};
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_collab::gateway::relay::{RelayRefusal, RelayShare};
use ferrum_collab::gateway::{CollabChannel, Gateway, GatewayConfig, GatewayEvent, MAX_CHANNELS, PlatformResolve};
use ferrum_collab::invite::{HostAddr, Invite};
use ferrum_collab::jail::{DEFAULT_EXCLUDES, Jail, Refusal, Rules};
use ferrum_collab::keys::{Secret, SessionId};
use ferrum_collab::net::limits::{Limits, SystemClock};
use ferrum_collab::net::listener::{Decision, HostConfig, HostEvent, Listener};
use ferrum_collab::sync::{HostDoc, HostEvent as DocEvent, HostOut, Snapshot};
use ferrum_gfx::Cx;
use ferrum_remote::{Msg, RemotePath, msg_types as msg};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Invalid collaboration messages from one guest before it is disconnected.
const MAX_STRIKES: u32 = 8;
/// Documents one guest may have open.
const MAX_DOCS_PER_GUEST: usize = 64;
/// Output waiting for one guest before it is disconnected ("connection too slow").
const MAX_OUTBOX: u64 = 32 << 20;
/// Integration of guests' messages per UI turn.
const TURN_BUDGET: Duration = Duration::from_millis(4);
/// A guest's Focus Participants requests acted on at most this often.
const FOCUS_EVERY: Duration = Duration::from_secs(5);
/// `Notice` code and text of a guest disconnected for a full outbox.
pub const NOTICE_TOO_SLOW: u16 = 1;
pub const TOO_SLOW_TEXT: &str = "The host disconnected you: your connection is too slow for this session.";
pub const TOAST_JOIN: &str = "collab.join";
pub const TOAST_STARTED: &str = "collab.started";

/// What a guest's sender thread sends, in order, with its size (counted in the guest's
/// outbox until sent).
#[allow(clippy::large_enum_variant)] // one per message in flight, like `Msg` itself
enum Out {
    Msg(CollabChannel, Msg, u64),
    Snapshot(Snapshot, u64),
    /// Send what is queued, then close the link.
    Close,
}

/// A join request on screen.
#[derive(Clone, Debug)]
pub struct Pending {
    pub ticket: u64,
    pub name: String,
    pub peer: SocketAddr,
    pub code: u32,
    /// The colour the participant will get.
    pub color: u8,
}

impl Pending {
    /// The text of the join request: the card's accessible name and its dump-state message.


    pub fn message(&self) -> String {
        format!("{} would like to join your collaboration session. (from {}, security code {})", self.name, self.peer.ip(), code_text(self.code))
    }
}

/// `493 201`.
pub fn code_text(code: u32) -> String {
    let c = code % 1_000_000;
    format!("{:03} {:03}", c / 1000, c % 1000)
}

pub struct Guest {
    pub id: u8,
    pub name: String,
    pub color: u8,
    pub read_only: bool,
    pub peer: SocketAddr,
    pub joined_at: Instant,
    gw: Arc<Gateway>,
    out: Sender<Out>,
    /// Bytes queued for the sender thread and not sent yet (the outbox of 6.3).
    queued: Arc<AtomicU64>,
    /// Documents-channel messages received and not integrated yet (with their size on the
    /// link: the credit goes back when they are integrated).
    inbox: VecDeque<(Msg, u32)>,
    strikes: u32,
    /// It said `Leave` (a close that follows is not a disconnect).
    left: bool,
    /// The host removed it, or it broke the protocol: no resume.
    final_end: bool,
    /// The last "tried to open an excluded file" notice (at most one a minute).
    excluded_notice: Option<Instant>,
    /// Its last Focus Participants request that was acted on.
    focus_at: Option<Instant>,
    /// Disconnected for a full outbox (being closed after its notice).
    too_slow: bool,
}

/// About what a message costs in the outbox (exact for ops and snapshot data).
fn approx_size(m: &Msg) -> u64 {
    let ops = |v: &[ferrum_remote_proto::wire::Bytes]| v.iter().map(|b| b.0.len() as u64).sum::<u64>();
    64 + match m {
        Msg::DocRelay(r) => ops(&r.ops),
        Msg::DocSnap(c) => c.data.len() as u64,
        Msg::DocSnapEnd(e) => ops(&e.tail),
        Msg::Roster(r) => 64 * r.participants.len() as u64,
        _ => 0,
    }
}

impl Guest {
    pub fn send(&self, ch: CollabChannel, m: Msg) {
        let n = approx_size(&m);
        self.queued.fetch_add(n, Ordering::SeqCst);
        let _ = self.out.send(Out::Msg(ch, m, n));
    }

    fn send_snapshot(&self, s: Snapshot) {
        // A snapshot is a rope clone (shared with the buffer): only its tail of ops counts.
        let n = 64 * 1024 + s.tail.iter().map(|b| b.0.len() as u64).sum::<u64>();
        self.queued.fetch_add(n, Ordering::SeqCst);
        let _ = self.out.send(Out::Snapshot(s, n));
    }
}

/// A relayed `DocOpen` the server checked: (guest, request id, virtual path, the server's
/// path and kind, or why not).
type Checked = (u8, u64, RemotePath, Result<(RemotePath, u8), RelayRefusal>);

/// A guest whose connection broke (not a leave, not a removal): its resume token admits it
/// again without approval within the listener's resume window. Its

/// document subscriptions stay, detached, so its unconfirmed ops travel with its
/// `DocResume`; they are dropped once the window has passed (checked at the end of a turn,
/// no timer).
#[derive(Clone, Debug)]
pub struct Departed {
    pub id: u8,
    pub name: String,
    pub color: u8,
    pub read_only: bool,
    pub at: Instant,
}

/// A document at least one guest has open (or asked for, while it loads).
pub struct SharedDoc {
    pub wire: u32,
    pub doc: DocId,
    pub path: RemotePath,
    pub hd: HostDoc,
    /// Opened for a guest without a tab: closed again when no guest has it and it is clean.
    pub background: bool,
    /// Requests waiting for the load: (guest, request id).
    waiting: Vec<(u8, u64)>,
}

pub struct HostSession {
    pub session: SessionId,
    /// The invite link with the secret: on the clipboard and in the test link file only;
    /// never in a dump, a log or the screen.
    link: String,
    pub masked: String,
    /// "Reachable at" rows: (class label, `addr:port`).
    pub addresses: Vec<(String, String)>,
    pub only_loopback: bool,
    pub port: u16,
    listener: Option<Listener>,
    pub root: PathBuf,
    pub root_name: String,
    jail: Arc<Jail>,
    /// The host's window is a remote: its folder and connection, relayed.
    pub relay: Option<Arc<RelayShare>>,
    /// The host connection generation the relay was given (it follows reconnects).
    relay_seen: (u64, bool),
    /// Guests' `DocOpen`s being checked by the server (relay): their answers.
    checks: (Sender<Checked>, Receiver<Checked>),
    checking: Vec<(u8, u64)>,
    pub read_only: bool,
    pub host_name: String,
    pub guests: BTreeMap<u8, Guest>,
    /// Disconnected guests that may still rejoin with their token.
    pub departed: BTreeMap<u8, Departed>,
    /// The listener's resume window (its departed are dropped after it, plus a margin).
    resume_window: Duration,
    pub pending: Vec<Pending>,
    pub docs: Vec<SharedDoc>,
    next_wire: u32,
    pub started: Instant,
    /// The host's decisions on join requests not admitted yet: ticket -> read-only.
    decisions: HashMap<u64, bool>,
    /// Guests' saves in progress: (document, guest, `DocSave` request id).
    saves: Vec<(DocId, u8, u64)>,
    /// The outbox bound (tests lower it).
    outbox_max: u64,
    /// The running agent as a participant.

    pub agent: Option<super::presence::AgentPart>,
    /// The invite as made at start (the SSH links are variants of it).
    invite: Invite,
    /// "Is <dest> this machine?", answered once per destination.
    ssh_this_machine: HashMap<String, bool>,
    /// The `ssh -N -R` meeting point on a server both sides reach, and where its link goes
    /// once the port is allocated (the test link file, when asked).
    pub forward: Option<ferrum_collab::net::ssh::ReverseForward>,
    forward_link_file: Option<PathBuf>,
    /// The SSH invite link: (destination, link), once made.
    ssh_link: Option<(String, String)>,
}

impl HostSession {
    pub fn link(&self) -> &str {
        &self.link
    }

    /// Lowest free colour index (the host is 0).
    pub fn free_color(&self) -> u8 {
        (1u8..8).find(|c| self.color_free(*c)).unwrap_or(7)
    }

    /// No guest, join request, agent or guest that may rejoin has colour `c`.
    pub fn color_free(&self, c: u8) -> bool {
        !self.guests.values().any(|g| g.color == c)
            && !self.pending.iter().any(|p| p.color == c)
            && self.agent.as_ref().is_none_or(|a| a.color != c)
            && !self.departed.values().any(|d| d.color == c)
    }

    /// The virtual path of a host file guests may open (inside the folder, not excluded).
    pub fn virtual_path(&self, real: &std::path::Path) -> Option<RemotePath> {
        if self.relay.is_some() {
            return None;
        }
        let v = self.jail.to_virtual(real)?;
        self.jail.admit(&v).ok()?;
        Some(v)
    }

    /// The virtual path of a host document guests may open: a local file, or (a remote
    /// window) a remote document under the shared folder.
    pub fn virtual_of(&self, p: &crate::host::HostPath) -> Option<RemotePath> {
        match (p, &self.relay) {
            (crate::host::HostPath::Local(real), None) => self.virtual_path(real),
            (crate::host::HostPath::Remote(r), Some(relay)) => {
                let v = relay.virtual_of(&self.jail, r)?;
                self.jail.admit(&v).ok()?;
                Some(v)
            }
            _ => None,
        }
    }

    /// The host file of a virtual path: locally through the whole jail (excluded and
    /// escaping paths are `None`); in a remote window the server path of steps 1 to 3 (the
    /// host opening its own file to follow a guest).
    pub fn host_path(&self, v: &RemotePath) -> Option<crate::host::HostPath> {
        match &self.relay {
            None => self.jail.check(v, &PlatformResolve).ok().map(crate::host::HostPath::Local),
            Some(r) => r.remote_of(&self.jail, v).ok().map(|(p, _)| crate::host::HostPath::Remote(p)),
        }
    }

    fn roster(&self, you: u8) -> Msg {
        let mut parts = vec![msg::ParticipantW { id: 0, name: self.host_name.clone(), color: 0, role: msg::RoleW::Host, agent: false, owner: None }];
        for g in self.guests.values() {
            parts.push(msg::ParticipantW { id: g.id, name: g.name.clone(), color: g.color, role: if g.read_only { msg::RoleW::ReadOnly } else { msg::RoleW::ReadWrite }, agent: false, owner: None });
        }
        if let Some(a) = &self.agent {
            parts.push(msg::ParticipantW { id: super::presence::AGENT_ID, name: a.name.clone(), color: a.color, role: msg::RoleW::ReadWrite, agent: true, owner: Some(0) });
        }
        Msg::Roster(msg::Roster { you, host_name: self.host_name.clone(), folder_name: self.root_name.clone(), read_only_session: self.read_only, participants: parts })
    }

    pub fn broadcast_roster(&self) {
        for g in self.guests.values() {
            g.send(CollabChannel::Session, self.roster(g.id));
        }
    }
}

/// `ferrum://collab/join?s=8f2c…&k=•••••`: the first 4 characters of `s`, nothing of `k`.


fn mask(link: &str) -> String {
    let s = link.split(['?', '&']).find_map(|f| f.strip_prefix("s=")).unwrap_or("");
    format!("ferrum://collab/join?s={}…&k=•••••", s.chars().take(4).collect::<String>())
}

fn class_label(ip: IpAddr) -> &'static str {
    use ferrum_platform::net::AddrClass::*;
    match ferrum_platform::net::classify(ip) {
        Tailscale => "Tailscale",
        PrivateV4 => "Local network",
        GlobalV4 => "Internet",
        _ => "IPv6",
    }
}

/// `ferrum.collab.start` / `startReadOnly`.
pub fn start(wb: &mut Workbench, cx: &mut Cx, read_only: bool, link_file: Option<PathBuf>) {
    if super::refused_off(wb, "start") {
        return;
    }
    if wb.collab.host.is_some() {
        wb.notify(Level::Info, "A collaboration session is already running.");
        return;
    }
    if wb.collab.guest.is_some() || wb.host.is_collab() {
        wb.notify(Level::Info, "A guest window cannot start a collaboration session.");
        return;
    }
    // The folder: local, or the folder of this remote window on its server.
    let (root, remote_root) = match wb.workspace.as_ref().map(|w| w.root.clone()) {
        Some(crate::host::HostPath::Local(p)) => (ferrum_platform::paths::canonicalize(&p).unwrap_or(p), None),
        Some(crate::host::HostPath::Remote(r)) => {
            let canonical = wb.host.remote().and_then(|h| h.facts.as_ref()).map(|f| f.canonical.clone()).unwrap_or(r);
            (PathBuf::from(canonical.display().into_owned()), Some(canonical))
        }
        None => {
            wb.notify(Level::Info, "Open a folder to start a collaboration session.");
            return;
        }
    };
    let root_name = match &remote_root {
        Some(r) => r.file_name().map(|n| String::from_utf8_lossy(n).into_owned()),
        None => root.file_name().map(|n| n.to_string_lossy().into_owned()),
    }
    .unwrap_or_else(|| "folder".into());
    let excludes: Vec<String> = match super::setting(wb, "ferrum.collab.excludeFiles") {
        Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        _ => DEFAULT_EXCLUDES.iter().map(|s| s.to_string()).collect(),
    };
    // A remote folder lives on a Linux server: its rules, whatever this machine is.
    let rules = if remote_root.is_some() { Rules { windows: false } } else { Rules::host() };
    let relay = remote_root.map(|r| RelayShare::new(r, wb.host.conn().cloned(), &wb.host.label()));
    let relay_seen = (wb.host.generation(), wb.host.conn().is_some());
    let jail = match Jail::new(root.clone(), &root_name, &excludes, rules) {
        Ok(j) => Arc::new(j),
        Err(e) => {
            wb.notify(Level::Error, &format!("Could not start the collaboration session: {e}."));
            return;
        }
    };
    let listen = super::setting(wb, "ferrum.collab.listen").as_str().unwrap_or("all").to_string();
    let port = super::setting(wb, "ferrum.collab.port").as_u64().unwrap_or(0).min(65535) as u16;
    let bind_ip = if listen == "loopback" { IpAddr::V4(Ipv4Addr::LOCALHOST) } else { IpAddr::V4(Ipv4Addr::UNSPECIFIED) };
    let host_name = super::user_name(wb);
    let mut limits = Limits::default();
    if super::test_mode()
        && let Some(n) = std::env::var("FERRUM_TEST_COLLAB_MAX").ok().and_then(|v| v.parse::<usize>().ok())
    {
        limits.max_participants = n.max(2);
    }
    limits.max_channels_per_guest = MAX_CHANNELS;
    if super::test_mode()
        && let Some(ms) = std::env::var("FERRUM_TEST_COLLAB_RESUME_MS").ok().and_then(|v| v.parse::<u64>().ok())
    {
        limits.resume_window = Duration::from_millis(ms);
    }
    let resume_window = limits.resume_window;
    let session = SessionId::generate();
    let secret = Secret::generate();
    let cfg = HostConfig { bind: SocketAddr::new(bind_ip, port), session, secret: secret.clone(), host_name: host_name.clone(), limits, clock: Arc::new(SystemClock::new()) };
    let listener = match Listener::start(cfg, wb.waker.clone()) {
        Ok(l) => l,
        Err(e) => {
            let msg = format!("Could not start the collaboration session: {e}.");
            log::error!("collab: {msg}");
            let cmd = if read_only { "ferrum.collab.startReadOnly" } else { "ferrum.collab.start" };
            wb.toasts.push_keyed("collab.failed", Level::Error, &msg, vec![ToastAction::new("Retry", cmd, Value::Null)], true);
            return;
        }
    };
    let port = listener.local_addr().port();
    // Addresses: Tailscale first, then private IPv4, then the rest.
    let local: Vec<IpAddr> = ferrum_platform::net::local_addresses().map(|v| v.into_iter().map(|a| a.ip).collect()).unwrap_or_default();
    let ips = if listen == "loopback" {
        Vec::new()
    } else {
        let all = ferrum_platform::net::invite_addresses(&local);
        if listen == "tailscale" { all.into_iter().filter(|ip| ferrum_platform::net::classify(*ip) == ferrum_platform::net::AddrClass::Tailscale).collect() } else { all }
    };
    let only_loopback = ips.is_empty();
    let mut addrs: Vec<HostAddr> = ips
        .iter()
        .map(|ip| match ip {
            IpAddr::V4(a) => HostAddr::V4(*a),
            IpAddr::V6(a) => HostAddr::V6(*a),
        })
        .collect();
    if addrs.is_empty() {
        // Same-machine joins still work (an SSH join, a test): the link needs an address.
        addrs.push(HostAddr::Dns("localhost".into()));
    }
    let addresses: Vec<(String, String)> = ips.iter().map(|ip| (class_label(*ip).to_string(), SocketAddr::new(*ip, port).to_string())).collect();
    let invite = Invite { session, secret, port, addrs, ssh: None, name: root_name.clone() };
    let link = invite.to_link();
    let invite_kept = invite.clone();
    let masked = mask(&link);
    cx.clipboard_set(&link);
    if let Some(f) = link_file.filter(|_| super::test_mode() && wb.start.test_mode) {
        // Written whole, then renamed: a reader never sees half a link.
        let tmp = f.with_extension("tmp");
        if std::fs::write(&tmp, format!("{link}\n")).and_then(|_| std::fs::rename(&tmp, &f)).is_err() {
            log::warn!("collab: cannot write the link file");
        }
    }
    log::info!("collab: session started on port {port} for {} ({} address(es){})", root.display(), addresses.len(), if read_only { ", read-only" } else { "" });
    wb.collab.host = Some(Box::new(HostSession {
        session,
        link,
        masked,
        addresses,
        only_loopback,
        port,
        listener: Some(listener),
        root,
        root_name,
        jail,
        relay,
        relay_seen,
        checks: unbounded(),
        checking: Vec::new(),
        read_only,
        host_name,
        guests: BTreeMap::new(),
        departed: BTreeMap::new(),
        resume_window,
        pending: Vec::new(),
        docs: Vec::new(),
        next_wire: 1,
        started: Instant::now(),
        decisions: HashMap::new(),
        saves: Vec::new(),
        agent: None,
        invite: invite_kept,
        ssh_this_machine: HashMap::new(),
        forward: None,
        forward_link_file: None,
        ssh_link: None,
        outbox_max: if super::test_mode() { std::env::var("FERRUM_TEST_COLLAB_OUTBOX").ok().and_then(|v| v.parse().ok()).unwrap_or(MAX_OUTBOX) } else { MAX_OUTBOX },
    }));
    // a hosting window gives its agents no Vault hub
    crate::vault::hub::refresh_attachments(wb);

    wb.collab.events = Counters::default();
    let mut text = "Invitation link copied to clipboard! Send it to anyone you trust or click \"More info\" to learn about secure sharing.".to_string();
    if cfg!(windows) {
        text.push_str(" Windows may ask to allow Ferrum on your network: guests can join after you allow it.");
    }
    let mut actions = vec![ToastAction::new("Copy again", "ferrum.collab.copyLink", Value::Null)];
    if !read_only {
        actions.push(ToastAction::new("Make read-only", "ferrum.collab.makeSessionReadOnly", Value::Null));
    }
    actions.push(ToastAction::new("More info", "ferrum.collab.moreInfo", Value::Null));
    wb.toasts.push_keyed(TOAST_STARTED, Level::Info, &text, actions, false);
    if only_loopback {
        wb.toasts.push_keyed(
            "collab.noAddress",
            Level::Warning,
            "No network address was found. Guests can only join through SSH.",
            vec![ToastAction::new("Invite Others through SSH", "ferrum.collab.copyLinkSsh", Value::Null)],
            false,
        );
    }
    super::update_status(wb);
    cx.request_redraw();
}

/// `ferrum.collab.copyLinkSsh`: an invite link guests join with through `ssh
/// -W`. `dest` is `ferrum.collab.sshDestination` (or the command's `destination`). When it
/// is this machine (asked once per destination, or the command's `thisMachine`), the link
/// names the listener's own port; otherwise the host opens a meeting point there, `ssh -N
/// -R 127.0.0.1:0:127.0.0.1:<port> -- <dest>`, and the link names the port the server
/// allocated.
pub fn copy_link_ssh(wb: &mut Workbench, cx: &mut Cx, args: &Value) {
    if super::refused_off(wb, "copy_link_ssh") {
        return;
    }
    let Some(h) = wb.collab.host.as_ref() else {
        return wb.notify(Level::Info, "Start a collaboration session first.");
    };
    let dest = args.get("destination").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| super::setting(wb, "ferrum.collab.sshDestination").as_str().unwrap_or("").trim().to_string());
    if dest.is_empty() {
        return wb.notify(Level::Info, "Set ferrum.collab.sshDestination in your user settings to the SSH destination (user@host) guests reach, then invite again.");
    }
    if !ferrum_remote::launcher::valid_ssh_destination(&dest) {
        return wb.notify(Level::Error, &format!("'{dest}' is not a host name Ferrum passes to ssh."));
    }
    let file = args.get("linkFile").and_then(Value::as_str).map(PathBuf::from).filter(|_| super::test_mode() && wb.start.test_mode);
    let known = args.get("thisMachine").and_then(Value::as_bool).or_else(|| h.ssh_this_machine.get(&dest).copied());
    match known {
        Some(this) => ssh_link_for(wb, cx, dest, this, file),
        None => {
            let d = dest.clone();
            let m = crate::modal::Modal::new(
                &format!("Is {dest} this machine?"),
                "Guests join through ssh to this destination. If it is another machine, Ferrum opens a forwarded port there for them (ssh -R).",
                &["Yes", "No", "Cancel"],
                2,
                move |wb, cx, i| {
                    if i < 2 {
                        ssh_link_for(wb, cx, d, i == 0, file);
                    }
                },
            )
            .safe_default(0);
            wb.show_modal(m);
        }
    }
}

fn ssh_link_for(wb: &mut Workbench, cx: &mut Cx, dest: String, this_machine: bool, file: Option<PathBuf>) {
    let waker = wb.waker.clone();
    let Some(h) = wb.collab.host.as_mut() else { return };
    h.ssh_this_machine.insert(dest.clone(), this_machine);
    if this_machine {
        let mut inv = h.invite.clone();
        inv.ssh = Some(dest.clone());
        let link = inv.to_link();
        h.ssh_link = Some((dest.clone(), link.clone()));
        publish_ssh_link(wb, cx, &dest, &link, file);
        return;
    }
    // A meeting point that already runs for this destination: its link.
    if let (Some(f), Some((d, l))) = (&h.forward, &h.ssh_link)
        && f.dest == dest
        && *d == dest
    {
        let link = l.clone();
        return publish_ssh_link(wb, cx, &dest, &link, file);
    }
    h.forward = None;
    h.ssh_link = None;
    match ferrum_collab::net::ssh::ReverseForward::start(&dest, h.port, waker) {
        Ok(f) => {
            h.forward = Some(f);
            h.forward_link_file = file;
            wb.notify(Level::Info, &format!("Opening a port for guests on {dest} through ssh…"));
        }
        Err(e) => wb.notify(Level::Error, &format!("Could not open a port on {dest}: {e}")),
    }
}

fn publish_ssh_link(wb: &mut Workbench, cx: &mut Cx, dest: &str, link: &str, file: Option<PathBuf>) {
    cx.clipboard_set(link);
    if let Some(f) = file {
        let tmp = f.with_extension("tmp");
        if std::fs::write(&tmp, format!("{link}\n")).and_then(|_| std::fs::rename(&tmp, &f)).is_err() {
            log::warn!("collab: cannot write the ssh link file");
        }
    }
    wb.collab.ui.copied = true;
    wb.notify(Level::Info, &format!("Invitation link copied to clipboard! Guests join through ssh to {dest}."));
}

/// The meeting point's events: its port goes into the SSH link; its end is reported.
fn poll_forward(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let Some(h) = wb.collab.host.as_mut() else { return false };
    let Some(f) = h.forward.as_ref() else { return false };
    let evs = f.poll();
    let dest = f.dest.clone();
    let mut changed = false;
    for ev in evs {
        changed = true;
        match ev {
            ferrum_collab::net::ssh::ForwardEvent::Ready(port) => {
                let Some(h) = wb.collab.host.as_mut() else { break };
                let mut inv = h.invite.clone();
                inv.ssh = Some(dest.clone());
                inv.port = port;
                let link = inv.to_link();
                h.ssh_link = Some((dest.clone(), link.clone()));
                let file = h.forward_link_file.take();
                log::info!("collab: guests reach the session through {dest}, port {port}");
                publish_ssh_link(wb, cx, &dest, &link, file);
            }
            ferrum_collab::net::ssh::ForwardEvent::Ended(why) => {
                if let Some(h) = wb.collab.host.as_mut() {
                    h.forward = None;
                    h.ssh_link = None;
                }
                wb.notify(Level::Error, &format!("The port for guests on {dest} closed: {why}"));
                break;
            }
        }
    }
    changed
}

/// The host decided on a request (`ferrum.collab.accept` / `reject`).
pub fn decide(wb: &mut Workbench, ticket: Option<u64>, accept: bool, read_only: bool) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    let Some(i) = (match ticket {
        Some(t) => h.pending.iter().position(|p| p.ticket == t),
        None => (!h.pending.is_empty()).then_some(0),
    }) else {
        return;
    };
    let p = h.pending.remove(i);
    if accept {
        h.decisions.insert(p.ticket, read_only);
    }
    if let Some(l) = &h.listener {
        l.decide(p.ticket, if accept { Decision::Accept } else { Decision::Reject });
    }
    if !accept {
        wb.collab.events.rejected += 1;
        log::info!("collab: the host rejected {}", p.name);
    }
    wb.toasts.dismiss_key(&format!("{TOAST_JOIN}.{}", p.ticket));
}

/// `ferrum.collab.end`, after the confirmation (or directly when nobody is connected).
pub fn end(wb: &mut Workbench, reason: u8) {
    let Some(mut h) = wb.collab.host.take() else { return };
    // hosting ended: what the next Claude Code process is told follows
    crate::vault::hub::refresh_attachments(wb);
    for g in h.guests.values() {
        g.send(CollabChannel::Session, Msg::SessionEnded(msg::SessionEnded { reason }));
        let _ = g.out.send(Out::Close);
    }
    for p in &h.pending {
        wb.toasts.dismiss_key(&format!("{TOAST_JOIN}.{}", p.ticket));
    }
    // Every shared buffer stops being shared (also for guests that could still have
    // rejoined); background documents nobody edited go.
    for sd in h.docs.drain(..) {
        let mut hd = sd.hd;
        if let Some(d) = wb.docs.get_mut(sd.doc) {
            for g in hd.guests() {
                hd.close(&mut d.buffer, g);
            }
            if d.buffer.is_shared() {
                d.buffer.collab_end();
            }
        }
        if sd.background && wb.docs.get(sd.doc).is_some_and(|d| d.views == 0 && !d.is_dirty()) {
            wb.docs.close(sd.doc);
        }
    }
    // The meeting point's ssh ends with the session.
    h.forward = None;
    if let Some(l) = h.listener.take() {
        // `stop` connects to the own port once and joins the accept thread: off the UI thread.
        let _ = std::thread::Builder::new().name("collab-stop".into()).spawn(move || l.stop());
    }
    wb.collab.events.ended += 1;
    super::presence::reset(wb, None);
    wb.toasts.dismiss_key(TOAST_STARTED);
    log::info!("collab: session ended ({} guest(s) disconnected)", h.guests.len());
    wb.collab.ui.popover = false;
    super::update_status(wb);
}

/// `ferrum.collab.end`: the confirmation when guests are connected.


pub fn request_end(wb: &mut Workbench) {
    let Some(h) = wb.collab.host.as_ref() else { return };
    let n = h.guests.len();
    if n == 0 {
        end(wb, 1);
        return;
    }
    let m = crate::modal::Modal::new(&format!("Stop the collaboration session? {n} participant(s) will be disconnected."), "", &["Stop", "Cancel"], 1, |wb, _cx, i| {
        if i == 0 {
            end(wb, 1);
        }
    })
    .safe_default(0);
    wb.show_modal(m);
}

fn sender_thread(gw: Arc<Gateway>, rx: Receiver<Out>, queued: Arc<AtomicU64>) {
    while let Ok(o) = rx.recv() {
        match o {
            Out::Msg(ch, m, n) => {
                let ok = gw.send_blocking(ch, &m);
                queued.fetch_sub(n, Ordering::SeqCst);
                if !ok && gw.is_closed() {
                    return;
                }
            }
            Out::Snapshot(s, n) => {
                for m in s.messages() {
                    if !gw.send_blocking(CollabChannel::Docs, &m) {
                        break;
                    }
                }
                queued.fetch_sub(n, Ordering::SeqCst);
            }
            Out::Close => {
                gw.flush_and_close(Duration::from_millis(500), "the host ended the session");
                return;
            }
        }
    }
}

/// Listener events and every guest's messages.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut changed = poll_forward(wb, cx);
    let Some(h) = wb.collab.host.as_mut() else { return changed };
    let events = h.listener.as_ref().map(Listener::poll).unwrap_or_default();
    changed |= !events.is_empty();
    for ev in events {
        match ev {
            HostEvent::JoinRequested(t) => {
                let Some(h) = wb.collab.host.as_mut() else { break };
                let name = ferrum_collab::presence::sanitize_name(&t.name, 64);
                let p = Pending { ticket: t.id, name, peer: t.peer, code: t.security_code, color: h.free_color() };
                let text = p.message();
                h.pending.push(p.clone());
                log::info!("collab: join request from {} ({})", t.peer, p.name);
                // Accept, Accept read-only, Reject; a

                // read-only session offers Accept read-only and Reject.
                let mut actions = Vec::new();
                if !h.read_only {
                    actions.push(ToastAction::new("Accept", "ferrum.collab.accept", json!({"ticket": p.ticket, "readOnly": false})));
                }
                actions.push(ToastAction::new("Accept read-only", "ferrum.collab.accept", json!({"ticket": p.ticket, "readOnly": true})));
                actions.push(ToastAction::new("Reject", "ferrum.collab.reject", json!({"ticket": p.ticket})));
                let key = format!("{TOAST_JOIN}.{}", p.ticket);
                wb.toasts.push_keyed(&key, Level::Info, &text, actions, true);
                super::ui::attach_join_card(wb, &key, &p);
            }
            HostEvent::JoinWithdrawn { ticket } => {
                if let Some(h) = wb.collab.host.as_mut() {
                    h.pending.retain(|p| p.ticket != ticket);
                }
                wb.toasts.dismiss_key(&format!("{TOAST_JOIN}.{ticket}"));
            }
            HostEvent::Admitted(a) => admitted(wb, *a),
        }
    }
    // Guests' messages and ends.
    let ids: Vec<u8> = wb.collab.host.as_ref().map(|h| h.guests.keys().copied().collect()).unwrap_or_default();
    for id in ids {
        let evs = match wb.collab.host.as_ref().and_then(|h| h.guests.get(&id)) {
            Some(g) => g.gw.poll(),
            None => continue,
        };
        let mut gone = None;
        for ev in evs {
            changed = true;
            match ev {
                GatewayEvent::Opened(CollabChannel::Session) => {
                    if let Some(h) = wb.collab.host.as_ref()
                        && let Some(g) = h.guests.get(&id)
                    {
                        g.send(CollabChannel::Session, h.roster(id));
                    }
                }
                // Every participant's last presence goes to the new guest.
                GatewayEvent::Opened(CollabChannel::Docs) => super::presence::snapshot_sent(wb, id),
                GatewayEvent::Message(CollabChannel::Session, m, _) => session_message(wb, cx, id, m),
                GatewayEvent::Message(CollabChannel::Docs, m, size) => {
                    if let Some(g) = wb.collab.host.as_mut().and_then(|h| h.guests.get_mut(&id)) {
                        g.inbox.push_back((m, size));
                    }
                }
                GatewayEvent::Closed(why) => {
                    gone = Some(why);
                    break;
                }
            }
        }
        if let Some(why) = gone {
            // What arrived before the end is the guest's work: integrated, whatever the
            // budget (a crashed guest's last edits are kept).
            integrate(wb, cx, Some(id), None);
            guest_gone(wb, id, &why);
        }
    }
    // Guests' documents messages, within the turn's budget.
    changed |= integrate(wb, cx, None, Some(Instant::now() + TURN_BUDGET));
    // Relayed `DocOpen`s the server checked.
    changed |= checked(wb);
    // Documents that finished loading for a waiting guest.
    changed |= serve_waiting(wb);
    flush(wb);
    if changed {
        cx.request_redraw();
    }
    changed
}

/// Integrate guests' documents messages in arrival order per guest, round robin between
/// guests: those of `only`, or of everyone; until `deadline` (then the waker continues
/// next turn). True when something was handled.
fn integrate(wb: &mut Workbench, cx: &mut Cx, only: Option<u8>, deadline: Option<Instant>) -> bool {
    let mut any = false;
    loop {
        let ids: Vec<u8> = match wb.collab.host.as_ref() {
            Some(h) => h.guests.iter().filter(|(g, x)| only.is_none_or(|o| o == **g) && !x.inbox.is_empty()).map(|(g, _)| *g).collect(),
            None => return any,
        };
        if ids.is_empty() {
            return any;
        }
        for id in ids {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                // More is waiting: the next turn continues (one wake, no timer).
                (wb.waker)();
                return any;
            }
            let next = wb.collab.host.as_mut().and_then(|h| h.guests.get_mut(&id)).and_then(|g| g.inbox.pop_front().map(|(m, n)| (m, n, g.gw.clone())));
            let Some((m, size, gw)) = next else { continue };
            any = true;
            docs_message(wb, cx, id, m);
            gw.consumed(CollabChannel::Docs, size);
        }
    }
}

fn admitted(wb: &mut Workbench, a: ferrum_collab::net::listener::Admitted) {
    let waker = wb.waker.clone();
    let Some(h) = wb.collab.host.as_mut() else { return };
    let color = h.pending.iter().find(|p| Some(p.ticket) == a.ticket).map(|p| p.color).unwrap_or_else(|| h.free_color());
    h.pending.retain(|p| Some(p.ticket) != a.ticket);
    let cfg = GatewayConfig { jail: h.jail.clone(), resolve: Arc::new(PlatformResolve), version: env!("CARGO_PKG_VERSION").into(), max_channels: MAX_CHANNELS, relay: h.relay.clone() };
    let name = ferrum_collab::presence::sanitize_name(&a.name, 64);
    // A resume admits only a participant the host keeps as departed (its name, colour and
    // role come from there); anything else would take the session's default role and the
    // request's name without an approval. Its token is revoked.
    if a.resumed && !h.departed.contains_key(&a.participant) {
        log::warn!("collab: participant {} presented a token it may not resume with", a.participant);
        if let Some(l) = &h.listener {
            l.participant_left(a.participant, false);
            l.revoke_resume(a.participant);
        }
        return;
    }
    let gw = match Gateway::start(a.reader, a.writer, cfg, waker) {
        Ok(g) => Arc::new(g),
        Err(e) => {
            log::error!("collab: cannot serve participant {}: {e}", a.participant);
            if let Some(l) = &h.listener {
                l.participant_left(a.participant, false);
                if !a.resumed {
                    l.revoke_resume(a.participant);
                }
            }
            return;
        }
    };
    let (tx, rx) = unbounded();
    let g2 = gw.clone();
    let queued = Arc::new(AtomicU64::new(0));
    let q2 = queued.clone();
    if std::thread::Builder::new().name("collab-send".into()).spawn(move || sender_thread(g2, rx, q2)).is_err() {
        gw.close("cannot start a thread");
        return;
    }
    // A resume token admitted it: the participant it was, with its name, colour and
    // role; its documents resume through `DocResume`.
    let back = if a.resumed { h.departed.remove(&a.participant) } else { None };
    let (name, color, read_only) = match &back {
        Some(d) => (d.name.clone(), d.color, d.read_only),
        None => (name, color, a.ticket.and_then(|t| h.decisions.remove(&t)).unwrap_or(h.read_only)),
    };
    log::info!(
        "collab: {} {} as participant {} from {}{}",
        name,
        if a.resumed { "rejoined" } else { "joined" },
        a.participant,
        a.peer,
        if read_only { " (read-only)" } else { "" }
    );
    h.guests.insert(
        a.participant,
        Guest {
            id: a.participant,
            name: name.clone(),
            color,
            read_only,
            peer: a.peer,
            joined_at: Instant::now(),
            gw,
            out: tx,
            queued,
            inbox: VecDeque::new(),
            strikes: 0,
            left: false,
            final_end: false,
            excluded_notice: None,
            focus_at: None,
            too_slow: false,
        },
    );
    for sd in &mut h.docs {
        sd.hd.set_readonly(a.participant, read_only);
    }
    h.broadcast_roster();
    if let Some(t) = a.ticket {
        wb.toasts.dismiss_key(&format!("{TOAST_JOIN}.{t}"));
    }
    if a.resumed {
        wb.collab.events.rejoined += 1;
        wb.notify(Level::Info, &format!("{name} rejoined the collaboration session."));
        return;
    }
    wb.collab.events.joined += 1;
    let text = if read_only { format!("{name} joined the collaboration session as read-only.") } else { format!("{name} joined the collaboration session.") };
    wb.notify(Level::Info, &text);
}

fn session_message(wb: &mut Workbench, cx: &mut Cx, id: u8, m: Msg) {
    match m {
        Msg::Leave(_) => {
            if let Some(g) = wb.collab.host.as_mut().and_then(|h| h.guests.get_mut(&id)) {
                g.left = true;
            }
        }
        // Focus Participants of a guest.
        // At most one every FOCUS_EVERY per guest (a guest repeating it took
        // the host's view over Stop and fanned out to every other guest).
        Msg::FocusRequest(_) => {
            let Some(g) = wb.collab.host.as_mut().and_then(|h| h.guests.get_mut(&id)) else { return };
            if g.focus_at.is_some_and(|t| t.elapsed() < FOCUS_EVERY) {
                return;
            }
            g.focus_at = Some(Instant::now());
            super::follow::focus_requested_by_guest(wb, cx, id)
        }
        other => strike(wb, id, other.name()),
    }
}

/// A guest broke the protocol: the eighth time it is disconnected.
fn strike(wb: &mut Workbench, id: u8, what: &str) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    let Some(g) = h.guests.get_mut(&id) else { return };
    g.strikes += 1;
    log::warn!("collab: participant {id}: unexpected {what} ({} of {MAX_STRIKES})", g.strikes);
    if g.strikes >= MAX_STRIKES {
        if let Some(l) = &h.listener {
            l.revoke_resume(id);
        }
        g.final_end = true;
        g.gw.close("protocol error");
    }
}

fn doc_of(m: &Msg) -> Option<u32> {
    Some(match m {
        Msg::DocReady(x) => x.doc,
        Msg::DocOps(x) => x.doc,
        Msg::DocAck(x) => x.doc,
        Msg::DocResync(x) => x.doc,
        Msg::DocClose(x) => x.doc,
        Msg::DocResume(x) => x.doc,
        _ => return None,
    })
}

fn docs_message(wb: &mut Workbench, cx: &mut Cx, id: u8, m: Msg) {
    match m {
        Msg::DocOpen(o) => open_for(wb, id, o.id, o.path),
        Msg::DocSave(s) => guest_save(wb, cx, id, s.id, s.doc),
        Msg::PresenceMine(p) => super::presence::received(wb, cx, id, p.presence),
        other => {
            let Some(wire) = doc_of(&other) else { return strike(wb, id, other.name()) };
            let Some(h) = wb.collab.host.as_mut() else { return };
            let Some(sd) = h.docs.iter_mut().find(|d| d.wire == wire) else { return };
            let Some(d) = wb.docs.get_mut(sd.doc) else { return };
            sd.hd.on_message(&mut d.buffer, id, other);
            let (doc, events) = (sd.doc, sd.hd.take_events());
            doc_events(wb, doc, events);
        }
    }
}

fn save_done(wb: &Workbench, guest: u8, request: u64, ok: bool, message: String) {
    if let Some(g) = wb.collab.host.as_ref().and_then(|h| h.guests.get(&guest)) {
        g.send(CollabChannel::Docs, Msg::DocSaveDone(msg::DocSaveDone { id: request, ok, message }));
    }
}

/// A guest's `DocSave`: the host's own save of that document, as if the host
/// had pressed Ctrl+S. A conflict prompt appears on the host only.
fn guest_save(wb: &mut Workbench, cx: &mut Cx, guest: u8, request: u64, wire: u32) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    let Some(g) = h.guests.get(&guest) else { return };
    if g.read_only {
        return save_done(wb, guest, request, false, super::docs::READ_ONLY.into());
    }
    let Some(doc) = h.docs.iter().find(|d| d.wire == wire && d.hd.guests().contains(&guest)).map(|d| d.doc) else {
        return save_done(wb, guest, request, false, "The host does not share this file any more.".into());
    };
    let Some(d) = wb.docs.get(doc) else { return };
    let title = d.title();
    if d.conflict {
        save_done(wb, guest, request, false, format!("The host needs to resolve a save conflict for '{title}'."));
        wb.save_doc(cx, doc, crate::workbench::SaveKind::Manual);
        return;
    }
    h.saves.push((doc, guest, request));
    log::info!("collab: participant {guest} saves '{title}'");
    if !wb.save_doc(cx, doc, crate::workbench::SaveKind::Manual) {
        save_finished(wb, doc, Some("The host did not save the file.".into()));
    }
}

/// The host's save of `doc` ended (`None`: written): guests that asked for it are told.
pub fn save_finished(wb: &mut Workbench, doc: DocId, error: Option<String>) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    if !h.saves.iter().any(|s| s.0 == doc) {
        return;
    }
    let done: Vec<(DocId, u8, u64)> = h.saves.iter().filter(|s| s.0 == doc).copied().collect();
    h.saves.retain(|s| s.0 != doc);
    for (_, g, r) in done {
        save_done(wb, g, r, error.is_none(), error.clone().unwrap_or_default());
    }
}

/// The text a guest gets for a failed save of the host.
pub fn save_failure_text(title: &str, e: &crate::docs::SaveFailure) -> String {
    use crate::docs::SaveFailure::*;
    match e {
        ReadOnly => "the file is read-only".into(),
        Lossy => "the file has characters its encoding cannot hold".into(),
        Other(s) => s.clone(),
        NotConnected(l) => format!("{l} is not connected"),
        RemoteIncomplete { why, .. } => why.clone(),
        Changed { .. } => format!("The host needs to resolve a save conflict for '{title}'."),
        Cancelled => "the save was cancelled".into(),
        #[allow(unreachable_patterns)]
        _ => "the save failed".into(),
    }
}

/// What a shared document's sync machine reported (after a message or a flush).
fn doc_events(wb: &mut Workbench, doc: DocId, events: Vec<DocEvent>) {
    for e in events {
        match e {
            DocEvent::Edited { edits, .. } => host_edited(wb, doc, &edits),
            DocEvent::Unshared => close_unshared(wb, doc),
            DocEvent::ProtocolError { guest, why } => strike(wb, guest, why),
            DocEvent::Resync { guest, reason } => log::info!("collab: document {doc} resynchronised for participant {guest} ({reason:?})"),
            // The guest's positions referred to its old text: the others' presence again.
            DocEvent::Snapshotted { guest } => super::presence::snapshot_sent(wb, guest),
            DocEvent::Resumed { .. } => {}
        }
    }
}

/// Guests' ops changed a host document: an edit like any other for the views, syntax,
/// language servers, the journal and autosave. A document opened in the background for a
/// guest gets a tab once it has unsaved changes: no unsaved text is ever invisible on
/// the host.
fn host_edited(wb: &mut Workbench, doc: DocId, edits: &[ferrum_text::TextEdit]) {
    wb.notify_edit(doc, None, edits, crate::docs::bus::EditOrigin::Remote);
    if wb.docs.get(doc).is_some_and(|d| d.views == 0 && d.is_dirty()) {
        wb.open_doc_background(doc);
    }
}

/// A guest's role changed (`makeReadOnly` / `makeReadWrite`, the session switch): its
/// documents follow at the end of the turn (`DocState`), the roster now.
pub fn set_role(wb: &mut Workbench, id: u8, read_only: bool) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    let Some(g) = h.guests.get_mut(&id) else { return };
    if g.read_only == read_only {
        return;
    }
    g.read_only = read_only;
    let name = g.name.clone();
    for sd in &mut h.docs {
        sd.hd.set_readonly(id, read_only);
    }
    h.broadcast_roster();
    log::info!("collab: {name} is {} now", if read_only { "read-only" } else { "read-write" });
    let text = if read_only { format!("{name} is read-only now.") } else { format!("{name} can edit now.") };
    wb.notify(Level::Info, &text);
    super::update_status(wb);
}

/// The popover's "Guests can edit" switch: off makes the session and every

/// guest read-only; on makes them read-write.
pub fn set_session_read_only(wb: &mut Workbench, read_only: bool) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    h.read_only = read_only;
    let ids: Vec<u8> = h.guests.keys().copied().collect();
    for id in ids {
        set_role(wb, id, read_only);
    }
    if let Some(h) = wb.collab.host.as_ref() {
        h.broadcast_roster();
    }
    super::update_status(wb);
}

/// Guests whose outbox passed the bound are disconnected ("connection too slow"); the
/// host never waits for them.
fn check_outboxes(wb: &mut Workbench) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    let max = h.outbox_max;
    for g in h.guests.values_mut() {
        let q = g.queued.load(Ordering::SeqCst);
        if q > max && !g.gw.is_closed() && !g.too_slow {
            log::warn!("collab: {} disconnected: connection too slow ({q} bytes waiting)", g.name);
            if let Some(l) = &h.listener {
                l.participant_left(g.id, false);
            }
            // The guest is told why: on its session channel, past the sender thread's
            // queue, which may still have room while the documents channel is stuck.
            // A short wait for it to leave, on a thread (the UI never waits).
            let gw = g.gw.clone();
            let spawned = std::thread::Builder::new().name("collab-too-slow".into()).spawn(move || {
                let notice = Msg::Notice(msg::Notice { code: NOTICE_TOO_SLOW, text: TOO_SLOW_TEXT.into() });
                if gw.send(CollabChannel::Session, &notice) {
                    std::thread::sleep(Duration::from_millis(300));
                }
                gw.close("connection too slow");
            });
            if spawned.is_ok() {
                g.too_slow = true;
                continue;
            }
            g.gw.close("connection too slow");
        }
    }
}

fn open_failed(wb: &Workbench, guest: u8, id: u64, kind: u16, message: &str) {
    if let Some(g) = wb.collab.host.as_ref().and_then(|h| h.guests.get(&guest)) {
        g.send(CollabChannel::Docs, Msg::DocOpenFailed(msg::DocOpenFailed { id, kind, message: message.into() }));
    }
}

/// `DocOpen`: the jail, then the host's document (opened in the background when no tab
/// shows it), then the subscription.
fn open_for(wb: &mut Workbench, guest: u8, id: u64, path: RemotePath) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    let count = h.docs.iter().filter(|d| d.hd.guests().contains(&guest) || d.waiting.iter().any(|w| w.0 == guest)).count() + h.checking.iter().filter(|c| c.0 == guest).count();
    if count >= MAX_DOCS_PER_GUEST {
        return open_failed(wb, guest, id, ferrum_remote::code::BUSY, "Too many open documents.");
    }
    let refused = |wb: &mut Workbench, why: Refusal| {
        wb.collab.events.refused_paths += 1;
        log::info!("collab: participant {guest} was refused a path ({why:?})");
        if why == Refusal::Excluded
            && let Some(g) = wb.collab.host.as_mut().and_then(|h| h.guests.get_mut(&guest))
            && g.excluded_notice.is_none_or(|t| t.elapsed() > Duration::from_secs(60))
        {
            g.excluded_notice = Some(Instant::now());
            let text = format!("{} tried to open an excluded file: {}", g.name, path.display());
            wb.toasts.push_keyed(&format!("collab.excluded.{guest}"), Level::Info, &text, Vec::new(), false);
        }
        open_failed(wb, guest, id, ferrum_remote::code::NOT_FOUND, "not found");
    };
    // A remote window: steps 1 to 3 here, step 4 by the server, off the UI thread.
    if let Some(relay) = h.relay.clone() {
        if let Err(why) = relay.remote_of(&h.jail, &path) {
            return refused(wb, why);
        }
        h.checking.push((guest, id));
        let (jail, tx, waker) = (h.jail.clone(), h.checks.0.clone(), wb.waker.clone());
        let spawned = std::thread::Builder::new().name("collab-doc-check".into()).spawn(move || {
            let r = relay.resolve(&jail, &path);
            let _ = tx.send((guest, id, path, r));
            waker();
        });
        if spawned.is_err() {
            h.checking.retain(|c| *c != (guest, id));
            open_failed(wb, guest, id, ferrum_remote::code::BUSY, "Too many open documents.");
        }
        return;
    }
    let real = match h.jail.check(&path, &PlatformResolve) {
        Ok(p) => p,
        Err(why) => return refused(wb, why),
    };
    if !real.is_file() {
        wb.collab.events.refused_paths += 1;
        return open_failed(wb, guest, id, ferrum_remote::code::NOT_FOUND, "not found");
    }
    let canonical = h.jail.to_virtual(&real).unwrap_or(path);
    let (doc, background) = match wb.docs.by_path(&real) {
        Some(d) => (d, false),
        None => (wb.docs.open(&real), true),
    };
    share_doc(wb, guest, id, canonical, doc, background);
}

/// The server's answers to relayed `DocOpen`s: a file is opened as the host's remote
/// document (or found among them) and shared.
fn checked(wb: &mut Workbench) -> bool {
    let Some(h) = wb.collab.host.as_mut() else { return false };
    let answers: Vec<Checked> = h.checks.1.try_iter().collect();
    let any = !answers.is_empty();
    for (guest, id, path, r) in answers {
        let Some(h) = wb.collab.host.as_mut() else { break };
        h.checking.retain(|c| *c != (guest, id));
        if !h.guests.contains_key(&guest) {
            continue;
        }
        match r {
            Ok((remote, 1)) => {
                let (doc, background) = match wb.docs.by_remote(&remote) {
                    Some(d) => (d, false),
                    None => (wb.docs.open_remote(&remote), true),
                };
                share_doc(wb, guest, id, path, doc, background);
            }
            Ok(_) | Err(RelayRefusal::NotFound(_)) => {
                wb.collab.events.refused_paths += 1;
                log::info!("collab: participant {guest} was refused a path (server check)");
                open_failed(wb, guest, id, ferrum_remote::code::NOT_FOUND, "not found");
            }
            Err(RelayRefusal::Offline(t)) => open_failed(wb, guest, id, ferrum_remote::code::DISCONNECTED, &t),
        }
    }
    any
}

/// Subscribe `guest` to the host document `doc` (at virtual path `canonical`) once it is
/// loaded.
fn share_doc(wb: &mut Workbench, guest: u8, id: u64, canonical: RemotePath, doc: DocId, background: bool) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    let i = match h.docs.iter().position(|d| d.doc == doc) {
        Some(i) => i,
        None => {
            let wire = h.next_wire;
            h.next_wire += 1;
            h.docs.push(SharedDoc { wire, doc, path: canonical, hd: HostDoc::new(wire, Default::default()), background, waiting: Vec::new() });
            h.docs.len() - 1
        }
    };
    h.docs[i].waiting.push((guest, id));
    serve_waiting(wb);
}

/// Subscribe the guests waiting for documents that are loaded now; fail those whose load
/// failed. Returns true when something happened.
pub fn serve_waiting(wb: &mut Workbench) -> bool {
    let Some(h) = wb.collab.host.as_mut() else { return false };
    let mut any = false;
    let mut failed: Vec<(u8, u64, String)> = Vec::new();
    for sd in &mut h.docs {
        if sd.waiting.is_empty() {
            continue;
        }
        let Some(d) = wb.docs.get(sd.doc) else {
            failed.extend(sd.waiting.drain(..).map(|(g, r)| (g, r, "not found".to_string())));
            continue;
        };
        match &d.load {
            LoadState::Loading => {}
            LoadState::Failed(why) => failed.extend(sd.waiting.drain(..).map(|(g, r)| (g, r, why.clone()))),
            LoadState::Ready => {
                for (g, r) in sd.waiting.drain(..) {
                    any = true;
                    let ro = h.guests.get(&g).is_none_or(|x| x.read_only);
                    sd.hd.open(g, r, sd.path.clone(), ro);
                }
            }
        }
    }
    h.docs.retain(|sd| !(sd.waiting.is_empty() && sd.hd.guests().is_empty() && wb.docs.get(sd.doc).is_none_or(|d| !d.is_ready())));
    for (g, r, why) in failed {
        any = true;
        open_failed(wb, g, r, ferrum_remote::code::IO, &why);
    }
    any
}

/// The end of a turn: every shared document sends what changed (snapshots, relays,
/// states, checks, floors), in order, to each guest's sender.
pub fn flush(wb: &mut Workbench) {
    // A remote window's connection after a reconnect (or its loss): the relay follows.
    let seen = (wb.host.generation(), wb.host.conn().is_some());
    let conn = wb.host.conn().cloned();
    let Some(h) = wb.collab.host.as_mut() else { return };
    if let Some(r) = &h.relay
        && h.relay_seen != seen
    {
        h.relay_seen = seen;
        log::info!("collab: the host's remote is {}", if seen.1 { "connected" } else { "not connected" });
        r.set_connection(conn);
    }
    let mut events = Vec::new();
    for sd in &mut h.docs {
        let Some(d) = wb.docs.get_mut(sd.doc) else { continue };
        if !d.is_ready() || sd.hd.guests().is_empty() {
            continue;
        }
        sd.hd.flush(&mut d.buffer);
        for o in sd.hd.take_out() {
            match o {
                HostOut::Msg(g, m) => {
                    if let Some(gu) = h.guests.get(&g) {
                        gu.send(CollabChannel::Docs, m);
                    }
                }
                HostOut::Snapshot(g, s) => {
                    if let Some(gu) = h.guests.get(&g) {
                        gu.send_snapshot(s);
                    }
                }
            }
        }
        let ev = sd.hd.take_events();
        if !ev.is_empty() {
            events.push((sd.doc, ev));
        }
    }
    for (doc, ev) in events {
        doc_events(wb, doc, ev);
    }
    check_outboxes(wb);
    if wb.collab.host.as_ref().is_some_and(|h| !h.departed.is_empty()) {
        expire_departed(wb);
    }
}

/// No guest has the document any more: a background document nobody edited is closed.
fn close_unshared(wb: &mut Workbench, doc: DocId) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    let Some(i) = h.docs.iter().position(|d| d.doc == doc && d.hd.guests().is_empty() && d.waiting.is_empty()) else { return };
    let sd = h.docs.remove(i);
    if sd.background && wb.docs.get(doc).is_some_and(|d| d.views == 0 && !d.is_dirty()) {
        wb.docs.close(doc);
    }
}

/// A guest's link ended: it left, was removed, or the connection broke.
fn guest_gone(wb: &mut Workbench, id: u8, why: &str) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    let Some(g) = h.guests.remove(&id) else { return };
    h.saves.retain(|s| s.1 != id);
    let _ = g.out.send(Out::Close);
    // A broken connection may come back with its resume token: its subscriptions
    // stay, detached; a leave, a removal or a protocol error ends them. A guest that left
    // comes back only with a new approval (its token is revoked).
    let may_rejoin = !g.left && !g.final_end;
    if let Some(l) = &h.listener {
        l.participant_left(id, g.final_end);
        if g.left && !g.final_end {
            l.revoke_resume(id);
        }
    }
    if may_rejoin {
        h.departed.insert(id, Departed { id, name: g.name.clone(), color: g.color, read_only: g.read_only, at: Instant::now() });
    }
    let mut unshared = Vec::new();
    for sd in &mut h.docs {
        sd.waiting.retain(|w| w.0 != id);
        if let Some(d) = wb.docs.get_mut(sd.doc) {
            if may_rejoin {
                sd.hd.detach(id);
            } else {
                sd.hd.close(&mut d.buffer, id);
            }
            if sd.hd.guests().is_empty() {
                unshared.push(sd.doc);
            }
        }
        let _ = sd.hd.take_events();
    }
    h.broadcast_roster();
    super::presence::forget(wb, id);
    for doc in unshared {
        close_unshared(wb, doc);
    }
    if g.left {
        wb.collab.events.left += 1;
        log::info!("collab: {} left", g.name);
        wb.notify(Level::Info, &format!("{} left the collaboration session.", g.name));
    } else {
        wb.collab.events.disconnected += 1;
        log::info!("collab: {} was disconnected ({why})", g.name);
        wb.notify(Level::Info, &format!("{} was disconnected from the collaboration session.", g.name));
    }
    super::update_status(wb);
}

/// `ferrum.collab.remove`: the guest is told and disconnected; its token is refused.
pub fn remove(wb: &mut Workbench, id: u8) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    if let Some(d) = h.departed.get(&id).cloned() {
        // Disconnected and not back yet: its token is refused from now on.
        if let Some(l) = &h.listener {
            l.participant_left(id, true);
        }
        forget_departed(wb, id);
        log::info!("collab: {} removed while disconnected", d.name);
        wb.notify(Level::Info, &format!("{} was removed from the collaboration session.", d.name));
        super::update_status(wb);
        return;
    }
    let Some(g) = h.guests.get_mut(&id) else { return };
    g.final_end = true;
    g.send(CollabChannel::Session, Msg::SessionEnded(msg::SessionEnded { reason: 2 }));
    let _ = g.out.send(Out::Close);
    if let Some(l) = &h.listener {
        l.participant_left(id, true);
    }
}

/// A guest that could have rejoined will not: its detached subscriptions end.
fn forget_departed(wb: &mut Workbench, id: u8) {
    let Some(h) = wb.collab.host.as_mut() else { return };
    if h.departed.remove(&id).is_none() {
        return;
    }
    let mut unshared = Vec::new();
    for sd in &mut h.docs {
        if let Some(d) = wb.docs.get_mut(sd.doc) {
            sd.hd.close(&mut d.buffer, id);
            if sd.hd.guests().is_empty() {
                unshared.push(sd.doc);
            }
        }
        let _ = sd.hd.take_events();
    }
    for doc in unshared {
        close_unshared(wb, doc);
    }
}

/// Departed guests whose resume window has passed (with a margin: the listener decides on
/// the token, and its decision may already be on the way) are forgotten. Checked at the
/// end of a turn: no timer.
fn expire_departed(wb: &mut Workbench) {
    let Some(h) = wb.collab.host.as_ref() else { return };
    let limit = h.resume_window + Duration::from_secs(30);
    let old: Vec<u8> = h.departed.values().filter(|d| d.at.elapsed() > limit).map(|d| d.id).collect();
    for id in old {
        log::info!("collab: participant {id} did not rejoin in time");
        forget_departed(wb, id);
    }
}

/// `ferrum.collab.test.dropGuest` (scripted tests): the guest's link breaks as if the
/// network had dropped it.
pub fn test_drop(wb: &mut Workbench, id: u8) {
    if let Some(g) = wb.collab.host.as_ref().and_then(|h| h.guests.get(&id)) {
        log::info!("collab: test: dropping participant {id}'s connection");
        g.gw.close("connection dropped (test)");
    }
}

/// `/collab` of a host.
pub fn dump(wb: &Workbench, h: &HostSession) -> Value {
    let th = &wb.theme;
    let _ = th;
    let mut parts = vec![json!({"id": 0, "name": h.host_name, "role": "host", "color": 0, "you": true, "agent": false})];
    for g in h.guests.values() {
        let (pending, peak) = g.gw.pending_input();
        parts.push(json!({
            "id": g.id, "name": g.name, "role": if g.read_only { "readOnly" } else { "readWrite" }, "color": g.color, "you": false, "peer": g.peer.ip().to_string(),
            "pendingInput": pending, "peakPending": peak, "inbox": g.inbox.len(), "outbox": g.queued.load(Ordering::SeqCst), "agent": false,
        }));
    }
    // The running agent is a participant of the roster, listed apart here so
    // that `participants` counts people.
    let agents: Vec<Value> = h.agent.iter().map(|a| json!({"id": super::presence::AGENT_ID, "name": a.name, "role": "agent", "color": a.color, "you": false, "agent": true, "owner": 0})).collect();
    let (sent, received) = h.guests.values().map(|g| g.gw.traffic()).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    json!({
        "role": "host",
        "readOnlySession": h.read_only,
        "link": "<redacted>",
        "linkMasked": h.masked,
        "addresses": h.addresses.iter().map(|(c, a)| json!({"class": c, "addr": a})).collect::<Vec<_>>(),
        "onlyLoopback": h.only_loopback,
        "port": h.port,
        "relay": h.relay.as_ref().map(|r| json!({"root": r.root().display(), "connected": r.conn().is_some()})),
        "sshLink": h.ssh_link.as_ref().map(|(d, _)| json!({"destination": d, "link": "<redacted>"})),
        "forward": h.forward.as_ref().map(|f| json!({"destination": f.dest, "pid": f.pid()})),
        "folder": h.root_name,
        "hostName": h.host_name,
        "participants": parts,
        "departed": h.departed.values().map(|d| json!({"id": d.id, "name": d.name})).collect::<Vec<_>>(),
        "agents": agents,
        "pending": h.pending.iter().map(|p| json!({"ticket": p.ticket, "name": p.name, "peer": p.peer.ip().to_string(), "code": code_text(p.code), "message": p.message(), "color": p.color})).collect::<Vec<_>>(),
        "docs": h.docs.iter().map(|sd| {
            let gens: Vec<Value> = sd.hd.guests().iter().filter_map(|g| sd.hd.sub_info(*g).map(|s| json!({"guest": g, "generation": s.generation, "phase": format!("{:?}", s.phase), "sent": s.sent, "acked": s.acked}))).collect();
            let st = wb.docs.get(sd.doc).map(|d| d.buffer.collab_stats());
            json!({
                "path": sd.path.display(),
                "doc": sd.wire,
                "guests": sd.hd.guests().len(),
                "subs": gens,
                "background": sd.background,
                "graphRuns": st.map(|s| s.graph_runs),
                "maxOpsMsg": sd.hd.stats().max_ops_msg,
                "integratedOps": sd.hd.stats().integrated_ops,
                "resyncs": sd.hd.stats().resyncs,
                "stats": format!("{:?}", sd.hd.stats()),
            })
        }).collect::<Vec<_>>(),
        "linkBytes": json!([sent, received]),
        "convergenceFailures": 0,
    })
}
