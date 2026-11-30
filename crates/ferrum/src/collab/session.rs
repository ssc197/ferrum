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

use super::Counters;
use crate::docs::{DocId, LoadState};
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use crossbeam_channel::{Receiver, Sender, unbounded};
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
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Invalid collaboration messages from one guest before it is disconnected.
const MAX_STRIKES: u32 = 8;
/// Documents one guest may have open.
const MAX_DOCS_PER_GUEST: usize = 64;
pub const TOAST_JOIN: &str = "collab.join";
pub const TOAST_STARTED: &str = "collab.started";

/// What a guest's sender thread sends, in order.
#[allow(clippy::large_enum_variant)] // one per message in flight, like `Msg` itself
enum Out {
    Msg(CollabChannel, Msg),
    Snapshot(Snapshot),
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
    strikes: u32,
    /// It said `Leave` (a close that follows is not a disconnect).
    left: bool,
    /// The last "tried to open an excluded file" notice (at most one a minute).
    excluded_notice: Option<Instant>,
}

impl Guest {
    fn send(&self, ch: CollabChannel, m: Msg) {
        let _ = self.out.send(Out::Msg(ch, m));
    }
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
    pub read_only: bool,
    pub host_name: String,
    pub guests: BTreeMap<u8, Guest>,
    pub pending: Vec<Pending>,
    pub docs: Vec<SharedDoc>,
    next_wire: u32,
    pub started: Instant,
}

impl HostSession {
    pub fn link(&self) -> &str {
        &self.link
    }

    /// Lowest free colour index (the host is 0).
    fn free_color(&self) -> u8 {
        (1u8..8).find(|c| !self.guests.values().any(|g| g.color == *c) && !self.pending.iter().any(|p| p.color == *c)).unwrap_or(7)
    }

    fn roster(&self, you: u8) -> Msg {
        let mut parts = vec![msg::ParticipantW { id: 0, name: self.host_name.clone(), color: 0, role: msg::RoleW::Host, agent: false, owner: None }];
        for g in self.guests.values() {
            parts.push(msg::ParticipantW { id: g.id, name: g.name.clone(), color: g.color, role: if g.read_only { msg::RoleW::ReadOnly } else { msg::RoleW::ReadWrite }, agent: false, owner: None });
        }
        Msg::Roster(msg::Roster { you, host_name: self.host_name.clone(), folder_name: self.root_name.clone(), read_only_session: self.read_only, participants: parts })
    }

    fn broadcast_roster(&self) {
        for g in self.guests.values() {
            g.send(CollabChannel::Session, self.roster(g.id));
        }
    }
}

/// `ferrum://collab/join?s=8f2c…&k=•••••`: the first 4 characters of `s`, nothing of `k`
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
    if wb.collab.host.is_some() {
        wb.notify(Level::Info, "A collaboration session is already running.");
        return;
    }
    if wb.collab.guest.is_some() || wb.host.is_collab() {
        wb.notify(Level::Info, "A guest window cannot start a collaboration session.");
        return;
    }
    let Some(root) = wb.workspace.as_ref().and_then(|w| w.local_root()).map(|p| p.to_path_buf()) else {
        if wb.workspace.is_some() {
            wb.notify(Level::Info, "Sharing a folder of a remote window arrives with a later update.");
        } else {
            wb.notify(Level::Info, "Open a folder to start a collaboration session.");
        }
        return;
    };
    let root = ferrum_platform::paths::canonicalize(&root).unwrap_or(root);
    let root_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "folder".into());
    let excludes: Vec<String> = match super::setting(wb, "ferrum.collab.excludeFiles") {
        Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        _ => DEFAULT_EXCLUDES.iter().map(|s| s.to_string()).collect(),
    };
    let jail = match Jail::new(root.clone(), &root_name, &excludes, Rules::host()) {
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
        read_only,
        host_name,
        guests: BTreeMap::new(),
        pending: Vec::new(),
        docs: Vec::new(),
        next_wire: 1,
        started: Instant::now(),
    }));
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
    let _ = read_only; // Every guest is read-only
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
    for g in h.guests.values() {
        g.send(CollabChannel::Session, Msg::SessionEnded(msg::SessionEnded { reason }));
        let _ = g.out.send(Out::Close);
    }
    for p in &h.pending {
        wb.toasts.dismiss_key(&format!("{TOAST_JOIN}.{}", p.ticket));
    }
    // Every shared buffer stops being shared; background documents nobody edited go.
    let guest_ids: Vec<u8> = h.guests.keys().copied().collect();
    for sd in h.docs.drain(..) {
        let mut hd = sd.hd;
        if let Some(d) = wb.docs.get_mut(sd.doc) {
            for g in &guest_ids {
                hd.close(&mut d.buffer, *g);
            }
            if d.buffer.is_shared() {
                d.buffer.collab_end();
            }
        }
        if sd.background && wb.docs.get(sd.doc).is_some_and(|d| d.views == 0 && !d.is_dirty()) {
            wb.docs.close(sd.doc);
        }
    }
    if let Some(l) = h.listener.take() {
        // `stop` connects to the own port once and joins the accept thread: off the UI thread.
        let _ = std::thread::Builder::new().name("collab-stop".into()).spawn(move || l.stop());
    }
    wb.collab.events.ended += 1;
    wb.toasts.dismiss_key(TOAST_STARTED);
    log::info!("collab: session ended ({} guest(s) disconnected)", h.guests.len());
    wb.collab.ui.popover = false;
    super::update_status(wb);
}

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

fn sender_thread(gw: Arc<Gateway>, rx: Receiver<Out>) {
    while let Ok(o) = rx.recv() {
        match o {
            Out::Msg(ch, m) => {
                if !gw.send_blocking(ch, &m) && gw.is_closed() {
                    return;
                }
            }
            Out::Snapshot(s) => {
                for m in s.messages() {
                    if !gw.send_blocking(CollabChannel::Docs, &m) {
                        break;
                    }
                }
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
    let Some(h) = wb.collab.host.as_mut() else { return false };
    let events = h.listener.as_ref().map(Listener::poll).unwrap_or_default();
    let mut changed = !events.is_empty();
    for ev in events {
        match ev {
            HostEvent::JoinRequested(t) => {
                let Some(h) = wb.collab.host.as_mut() else { break };
                let name = ferrum_collab::presence::sanitize_name(&t.name, 64);
                let p = Pending { ticket: t.id, name, peer: t.peer, code: t.security_code, color: h.free_color() };
                let text = p.message();
                h.pending.push(p.clone());
                log::info!("collab: join request from {} ({})", t.peer, p.name);
                // Every guest is read-only, so the card offers what a read-only session
                // offers: Accept Read-Only and Reject.
                let actions = vec![
                    ToastAction::new("Accept read-only", "ferrum.collab.accept", json!({"ticket": p.ticket, "readOnly": true})),
                    ToastAction::new("Reject", "ferrum.collab.reject", json!({"ticket": p.ticket})),
                ];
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
                GatewayEvent::Opened(CollabChannel::Docs) => {}
                GatewayEvent::Message(CollabChannel::Session, m) => session_message(wb, id, m),
                GatewayEvent::Message(CollabChannel::Docs, m) => docs_message(wb, id, m),
                GatewayEvent::Closed(why) => {
                    guest_gone(wb, id, &why);
                    break;
                }
            }
        }
    }
    // Documents that finished loading for a waiting guest.
    changed |= serve_waiting(wb);
    flush(wb);
    if changed {
        cx.request_redraw();
    }
    changed
}

fn admitted(wb: &mut Workbench, a: ferrum_collab::net::listener::Admitted) {
    let waker = wb.waker.clone();
    let Some(h) = wb.collab.host.as_mut() else { return };
    let color = h.pending.iter().find(|p| Some(p.ticket) == a.ticket).map(|p| p.color).unwrap_or_else(|| h.free_color());
    h.pending.retain(|p| Some(p.ticket) != a.ticket);
    let cfg = GatewayConfig { jail: h.jail.clone(), resolve: Arc::new(PlatformResolve), version: env!("CARGO_PKG_VERSION").into(), max_channels: MAX_CHANNELS };
    let name = ferrum_collab::presence::sanitize_name(&a.name, 64);
    let gw = match Gateway::start(a.reader, a.writer, cfg, waker) {
        Ok(g) => Arc::new(g),
        Err(e) => {
            log::error!("collab: cannot serve participant {}: {e}", a.participant);
            if let Some(l) = &h.listener {
                l.participant_left(a.participant, false);
            }
            return;
        }
    };
    let (tx, rx) = unbounded();
    let g2 = gw.clone();
    if std::thread::Builder::new().name("collab-send".into()).spawn(move || sender_thread(g2, rx)).is_err() {
        gw.close("cannot start a thread");
        return;
    }
    log::info!("collab: {} joined as participant {} from {}", name, a.participant, a.peer);
    h.guests.insert(a.participant, Guest { id: a.participant, name: name.clone(), color, read_only: true, peer: a.peer, joined_at: Instant::now(), gw, out: tx, strikes: 0, left: false, excluded_notice: None });
    h.broadcast_roster();
    if let Some(t) = a.ticket {
        wb.toasts.dismiss_key(&format!("{TOAST_JOIN}.{t}"));
    }
    wb.collab.events.joined += 1;
    wb.notify(Level::Info, &format!("{name} joined the collaboration session as read-only."));
}

fn session_message(wb: &mut Workbench, id: u8, m: Msg) {
    match m {
        Msg::Leave(_) => {
            if let Some(g) = wb.collab.host.as_mut().and_then(|h| h.guests.get_mut(&id)) {
                g.left = true;
            }
        }
        Msg::FocusRequest(_) | Msg::PresenceMine(_) => {}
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

fn docs_message(wb: &mut Workbench, id: u8, m: Msg) {
    match m {
        Msg::DocOpen(o) => open_for(wb, id, o.id, o.path),
        Msg::DocSave(s) => {
            if let Some(g) = wb.collab.host.as_ref().and_then(|h| h.guests.get(&id)) {
                g.send(CollabChannel::Docs, Msg::DocSaveDone(msg::DocSaveDone { id: s.id, ok: false, message: "Cannot edit in a read-only collaboration session.".into() }));
            }
        }
        Msg::PresenceMine(_) => {}
        other => {
            let Some(wire) = doc_of(&other) else { return strike(wb, id, other.name()) };
            let Some(h) = wb.collab.host.as_mut() else { return };
            let Some(sd) = h.docs.iter_mut().find(|d| d.wire == wire) else { return };
            let Some(d) = wb.docs.get_mut(sd.doc) else { return };
            sd.hd.on_message(&mut d.buffer, id, other);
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
    let count = h.docs.iter().filter(|d| d.hd.guests().contains(&guest) || d.waiting.iter().any(|w| w.0 == guest)).count();
    if count >= MAX_DOCS_PER_GUEST {
        return open_failed(wb, guest, id, ferrum_remote::code::BUSY, "Too many open documents.");
    }
    let real = match h.jail.check(&path, &PlatformResolve) {
        Ok(p) => p,
        Err(why) => {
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
            return open_failed(wb, guest, id, ferrum_remote::code::NOT_FOUND, "not found");
        }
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
                    sd.hd.open(g, r, sd.path.clone(), true);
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
    let Some(h) = wb.collab.host.as_mut() else { return };
    let mut unshared = Vec::new();
    let mut strikes = Vec::new();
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
                        let _ = gu.out.send(Out::Snapshot(s));
                    }
                }
            }
        }
        for e in sd.hd.take_events() {
            match e {
                DocEvent::Unshared => unshared.push(sd.doc),
                DocEvent::ProtocolError { guest, why } => strikes.push((guest, why)),
                DocEvent::Resync { guest, reason } => log::info!("collab: document {} resynchronised for participant {guest} ({reason:?})", sd.wire),
                // No guest edit reaches the host.
                DocEvent::Edited { .. } | DocEvent::Snapshotted { .. } | DocEvent::Resumed { .. } => {}
            }
        }
    }
    for doc in unshared {
        close_unshared(wb, doc);
    }
    for (g, why) in strikes {
        strike(wb, g, why);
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
    let _ = g.out.send(Out::Close);
    if let Some(l) = &h.listener {
        l.participant_left(id, false);
    }
    let mut unshared = Vec::new();
    for sd in &mut h.docs {
        sd.waiting.retain(|w| w.0 != id);
        if let Some(d) = wb.docs.get_mut(sd.doc) {
            sd.hd.close(&mut d.buffer, id);
            if sd.hd.guests().is_empty() {
                unshared.push(sd.doc);
            }
        }
        let _ = sd.hd.take_events();
    }
    h.broadcast_roster();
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
    let Some(g) = h.guests.get(&id) else { return };
    g.send(CollabChannel::Session, Msg::SessionEnded(msg::SessionEnded { reason: 2 }));
    let _ = g.out.send(Out::Close);
    if let Some(l) = &h.listener {
        l.participant_left(id, true);
    }
}

/// `/collab` of a host.
pub fn dump(wb: &Workbench, h: &HostSession) -> Value {
    let th = &wb.theme;
    let _ = th;
    let mut parts = vec![json!({"id": 0, "name": h.host_name, "role": "host", "color": 0, "you": true})];
    for g in h.guests.values() {
        parts.push(json!({"id": g.id, "name": g.name, "role": if g.read_only { "readOnly" } else { "readWrite" }, "color": g.color, "you": false, "peer": g.peer.ip().to_string()}));
    }
    let (sent, received) = h.guests.values().map(|g| g.gw.traffic()).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    json!({
        "role": "host",
        "readOnlySession": h.read_only,
        "link": "<redacted>",
        "linkMasked": h.masked,
        "addresses": h.addresses.iter().map(|(c, a)| json!({"class": c, "addr": a})).collect::<Vec<_>>(),
        "onlyLoopback": h.only_loopback,
        "port": h.port,
        "folder": h.root_name,
        "hostName": h.host_name,
        "participants": parts,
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
                "stats": format!("{:?}", sd.hd.stats()),
            })
        }).collect::<Vec<_>>(),
        "linkBytes": json!([sent, received]),
        "convergenceFailures": 0,
    })
}
