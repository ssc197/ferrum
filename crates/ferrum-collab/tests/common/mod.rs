//! A simulated collaboration session for the sync tests: one host (`HostDoc` over a real
//! `Buffer`), guests (`GuestDoc`s, each with its real `Buffer`), the presence model on
//! every participant, and a network of per-guest links with seeded delays.
//!
//! Each link has two directions, each one ordered (what TCP gives): a message's delivery
//! time is never before the one queued ahead of it. Faults:
//! * delay: every message waits 0 to `max_delay` ticks; links are independent, so
//!   messages of different guests interleave in any order;
//! * loss: a connection drop clears both directions of a link (everything in flight is
//!   lost), detaches both sides, and a later reconnect resumes;
//! * hostile network (a per-run switch): with small probabilities a message is duplicated,
//!   or delivered ahead of messages queued before it (reordered within a direction). TCP
//!   and the Noise records never do this; the sync layer must still never diverge
//!   silently: it detects it and resynchronises.

#![allow(dead_code)]

use ferrum_collab::presence::{CharEdit, Publisher, Relay, RemoteCarets, char_edits, map_pos};
use ferrum_collab::sync::{GuestDoc, GuestEvent, GuestId, HostDoc, HostEvent, HostOut, Limits, ResyncReason};
use ferrum_remote_proto::RemotePath;
use ferrum_remote_proto::msg::{self, Msg, PresenceW};
use ferrum_text::oplog::GRAPH_MAX_RUNS;
use ferrum_text::{Buffer, TextEdit};
use std::collections::BTreeMap;

pub const DOC: u32 = 1;

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
    pub fn chance(&mut self, per_mille: u64) -> bool {
        self.below(1000) < per_mille
    }
}

pub fn path() -> RemotePath {
    RemotePath::parse("/proj/doc.txt").unwrap()
}

pub fn pres(c: u64) -> PresenceW {
    PresenceW { doc: Some(DOC), path: Some(path()), sels: vec![(c, c)], top_line: 0, lines: 40 }
}

#[derive(Default, Debug, Clone)]
pub struct NetStats {
    pub sent: u64,
    pub delivered: u64,
    pub lost: u64,
    pub duplicated: u64,
    pub reordered: u64,
    pub drops: u64,
}

#[derive(Default)]
pub struct Dir {
    q: Vec<(u64, Msg)>,
}

impl Dir {
    pub fn len(&self) -> usize {
        self.q.len()
    }
}

#[derive(Default)]
pub struct Link {
    pub up: Dir,
    pub down: Dir,
}

pub struct Host {
    pub buf: Buffer,
    pub doc: HostDoc,
    pub caret: u64,
    pub publisher: Publisher,
    pub carets: RemoteCarets,
    pub relay: Relay,
}

pub struct Guest {
    pub id: GuestId,
    pub doc: Option<GuestDoc>,
    pub readonly: bool,
    pub never_ack: bool,
    pub connected: bool,
    pub caret: u64,
    pub publisher: Publisher,
    pub carets: RemoteCarets,
    pub next_id: u64,
    pub disconnected_ever: bool,
}

#[derive(Default, Debug, Clone)]
pub struct WorldStats {
    pub resyncs: BTreeMap<(GuestId, u8), u64>,
    pub protocol_errors: u64,
    pub lost_changes: u64,
    pub convergence_failures: u64,
    pub injected_corruptions: u64,
    pub max_graph_runs: usize,
    pub max_presence_sels: usize,
    pub local_edits: u64,
    pub resumes: u64,
    pub joins: u64,
    pub replacements: u64,
}

pub struct World {
    pub host: Host,
    pub guests: Vec<Guest>,
    pub links: Vec<Link>,
    pub now: u64,
    pub rng: Rng,
    pub max_delay: u64,
    pub hostile: bool,
    pub net: NetStats,
    pub limits: Limits,
    pub corrupt_next_check: bool,
    pub stats: WorldStats,
    /// Every host turn: the text never contains this char (only read-only guests type it).
    pub forbidden: Option<char>,
}

fn readonly_marker_ok(text: &str, forbidden: Option<char>) -> bool {
    forbidden.is_none_or(|c| !text.contains(c))
}

impl World {
    /// Guest ids are 1..=n; `readonly[i]` for guest i+1.
    pub fn new(text: &str, readonly: &[bool], limits: Limits, seed: u64) -> World {
        let buf = Buffer::from_str(text);
        let host = Host { buf, doc: HostDoc::new(DOC, limits.clone()), caret: 0, publisher: Publisher::default(), carets: RemoteCarets::default(), relay: Relay::default() };
        let guests = readonly
            .iter()
            .enumerate()
            .map(|(i, &ro)| Guest {
                id: i as GuestId + 1,
                doc: None,
                readonly: ro,
                never_ack: false,
                connected: true,
                caret: 0,
                publisher: Publisher::default(),
                carets: RemoteCarets::default(),
                next_id: 1,
                disconnected_ever: false,
            })
            .collect();
        let links = readonly.iter().map(|_| Link::default()).collect();
        let mut w = World {
            host,
            guests,
            links,
            now: 0,
            rng: Rng(seed),
            max_delay: 6,
            hostile: false,
            net: NetStats::default(),
            limits,
            corrupt_next_check: false,
            stats: WorldStats::default(),
            forbidden: None,
        };
        w.host.publisher.set(pres(0));
        w
    }

    fn gi(&self, g: GuestId) -> usize {
        g as usize - 1
    }

    // ------------------------------------------------------------------ the network

    fn push(&mut self, g: GuestId, up: bool, m: Msg) {
        self.net.sent += 1;
        let i = self.gi(g);
        let delay = self.rng.below(self.max_delay + 1);
        let hostile = self.hostile;
        let dup = hostile && self.rng.chance(15);
        let reorder = hostile && self.rng.chance(15);
        let now = self.now;
        let d = if up { &mut self.links[i].up } else { &mut self.links[i].down };
        let last = d.q.last().map_or(0, |x| x.0);
        let t = if reorder {
            self.net.reordered += 1;
            now
        } else {
            (now + delay).max(last)
        };
        // Stable: after every message due at or before `t`.
        let at = d.q.partition_point(|x| x.0 <= t);
        if dup {
            self.net.duplicated += 1;
            let t2 = (t + 1 + delay).max(last);
            let at2 = d.q.partition_point(|x| x.0 <= t2);
            d.q.insert(at2, (t2, m.clone()));
        }
        d.q.insert(at, (t, m));
    }

    pub fn send_up(&mut self, g: GuestId, m: Msg) {
        if self.guests[self.gi(g)].connected {
            self.push(g, true, m);
        } else {
            self.net.lost += 1;
        }
    }

    pub fn send_down(&mut self, g: GuestId, m: Msg) {
        if self.guests[self.gi(g)].connected {
            self.push(g, false, m);
        } else {
            self.net.lost += 1;
        }
    }

    pub fn in_flight(&self) -> usize {
        self.links.iter().map(|l| l.up.len() + l.down.len()).sum()
    }

    /// Deliver up to `max` due messages on one direction of guest `g`'s link, as one wake
    /// of the receiver (its turn ends after them).
    pub fn deliver(&mut self, g: GuestId, up: bool, max: usize) -> usize {
        let i = self.gi(g);
        let mut got = Vec::new();
        {
            let now = self.now;
            let d = if up { &mut self.links[i].up } else { &mut self.links[i].down };
            while got.len() < max && d.q.first().is_some_and(|x| x.0 <= now) {
                got.push(d.q.remove(0).1);
            }
        }
        let n = got.len();
        self.net.delivered += n as u64;
        for m in got {
            if std::env::var("FERRUM_SIM_TRACE").is_ok_and(|v| v == g.to_string()) && !matches!(m, Msg::PresenceOf(_) | Msg::PresenceMine(_)) {
                let s = format!("{m:?}");
                eprintln!("t{} {} g{g}: {}", self.now, if up { "up" } else { "down" }, s.chars().take(160).collect::<String>() + &format!(" [{}]", if let Msg::DocSnapEnd(e) = &m { e.upto } else { 0 }));
            }
            if up { self.host_receive(g, m) } else { self.guest_receive(g, m) }
        }
        if n > 0 {
            if up { self.host_turn() } else { self.guest_turn(g) }
        }
        n
    }

    /// Deliver everything queued from guest `g` to the host now, whatever its delay.
    pub fn deliver_all_up(&mut self, g: GuestId) -> usize {
        let i = self.gi(g);
        let got: Vec<Msg> = self.links[i].up.q.drain(..).map(|x| x.1).collect();
        let n = got.len();
        self.net.delivered += n as u64;
        for m in got {
            self.host_receive(g, m);
        }
        self.host_turn();
        n
    }

    // ------------------------------------------------------------------ the host

    fn allowed(_: u8, _: &PresenceW) -> bool {
        true
    }

    fn connected_guests(&self) -> Vec<u8> {
        self.guests.iter().filter(|g| g.connected).map(|g| g.id).collect()
    }

    pub fn host_receive(&mut self, g: GuestId, m: Msg) {
        match m {
            Msg::DocOpen(o) => {
                let ro = self.guests[self.gi(g)].readonly;
                self.host.doc.open(g, o.id, o.path, ro);
            }
            Msg::PresenceMine(p) => {
                self.stats.max_presence_sels = self.stats.max_presence_sels.max(p.presence.sels.len());
                let len = self.host.buf.rope().len_chars() as u64;
                self.host.carets.receive(g, p.presence.clone(), |d| (d == DOC).then_some(len));
                let to = self.connected_guests();
                self.host.relay.publish(g, p.presence, &to, &Self::allowed);
            }
            m => self.host.doc.on_message(&mut self.host.buf, g, m),
        }
        self.host_events();
    }

    fn host_events(&mut self) {
        for e in self.host.doc.take_events() {
            match e {
                HostEvent::Edited { chars, .. } => {
                    self.host.caret = chars.iter().fold(self.host.caret, map_pos);
                    self.host.carets.edited(DOC, &chars);
                    self.host.publisher.set(pres(self.host.caret));
                    self.host.publisher.remote_batch(DOC, !chars.is_empty());
                }
                HostEvent::Snapshotted { guest } | HostEvent::Resumed { guest } => self.host.relay.resend_to(guest, &Self::allowed),
                HostEvent::Resync { guest, reason } => *self.stats.resyncs.entry((guest, reason as u8)).or_default() += 1,
                HostEvent::ProtocolError { .. } => self.stats.protocol_errors += 1,
                HostEvent::Unshared => {}
            }
        }
    }

    /// The end of a host UI turn.
    pub fn host_turn(&mut self) {
        self.host.doc.flush(&mut self.host.buf);
        self.host_events();
        for o in self.host.doc.take_out() {
            match o {
                HostOut::Msg(g, mut m) => {
                    if let Msg::DocCheck(c) = &mut m
                        && self.corrupt_next_check
                        && let Some(h) = c.hash.as_mut()
                    {
                        h.1 ^= 1;
                        self.corrupt_next_check = false;
                        self.stats.injected_corruptions += 1;
                    }
                    self.send_down(g, m)
                }
                HostOut::Snapshot(g, s) => {
                    for m in s.messages() {
                        self.send_down(g, m);
                    }
                }
            }
        }
        if let Some(p) = self.host.publisher.take() {
            let to = self.connected_guests();
            self.host.relay.publish(0, p, &to, &Self::allowed);
        }
        for (g, m) in self.host.relay.take() {
            self.send_down(g, m);
        }
        let st = self.host.buf.collab_stats();
        self.stats.max_graph_runs = self.stats.max_graph_runs.max(st.graph_runs);
        assert!(st.graph_runs <= GRAPH_MAX_RUNS);
        assert!(readonly_marker_ok(&self.host.buf.text(), self.forbidden), "a read-only guest's text reached the host");
    }

    /// A local edit on the host: `f` edits the buffer at the caret and returns the edits
    /// and, for typing, the new caret.
    pub fn host_edit(&mut self, f: impl FnOnce(&mut Buffer, u64) -> (Vec<TextEdit>, Option<u64>)) {
        let before = self.host.buf.rope().clone();
        let caret = self.host.caret.min(before.len_chars() as u64);
        let (edits, set) = f(&mut self.host.buf, caret);
        let chars = char_edits(&before, &edits);
        self.host.caret = set.unwrap_or_else(|| chars.iter().fold(caret, map_pos)).min(self.host.buf.rope().len_chars() as u64);
        self.host.carets.edited(DOC, &chars);
        self.host.publisher.set(pres(self.host.caret));
        self.stats.local_edits += 1;
        self.host_turn();
    }

    pub fn host_move(&mut self, c: u64) {
        self.host.caret = c.min(self.host.buf.rope().len_chars() as u64);
        self.host.publisher.set(pres(self.host.caret));
        self.host_turn();
    }

    pub fn host_save(&mut self) {
        let s = self.host.buf.state_ids().0;
        self.host.buf.mark_saved(s);
        self.host_turn();
    }

    /// The host's buffer object is replaced (same text, new object: "Reopen with Encoding").
    pub fn replace_host_buffer(&mut self) {
        let mut b = Buffer::from_str(&self.host.buf.text());
        self.host.doc.buffer_replaced(&mut b);
        self.host.buf = b;
        self.stats.replacements += 1;
        self.host_events();
        self.host_turn();
    }

    // ------------------------------------------------------------------ guests

    pub fn open(&mut self, g: GuestId) {
        let i = self.gi(g);
        let id = self.guests[i].next_id;
        self.guests[i].next_id += 1;
        let (d, m) = GuestDoc::open(id, path(), self.limits.clone());
        self.guests[i].doc = Some(d);
        self.stats.joins += 1;
        self.send_up(g, m);
    }

    pub fn close(&mut self, g: GuestId) {
        let i = self.gi(g);
        if let Some(mut d) = self.guests[i].doc.take()
            && let Some(m) = d.close()
        {
            self.send_up(g, m);
        }
        self.guests[i].publisher.set(ferrum_collab::presence::nowhere());
        self.guest_turn(g);
    }

    pub fn guest_receive(&mut self, g: GuestId, m: Msg) {
        let i = self.gi(g);
        let gu = &mut self.guests[i];
        match m {
            Msg::PresenceOf(p) => {
                self.stats.max_presence_sels = self.stats.max_presence_sels.max(p.presence.sels.len());
                let len = gu.doc.as_ref().and_then(|d| d.buffer()).map(|b| b.rope().len_chars() as u64);
                gu.carets.receive(p.participant, p.presence, |d| if d == DOC { len } else { None });
            }
            m => {
                if let Some(d) = gu.doc.as_mut() {
                    d.on_message(m);
                }
            }
        }
        self.guest_events(g);
    }

    fn guest_events(&mut self, g: GuestId) {
        let i = self.gi(g);
        let gu = &mut self.guests[i];
        let Some(d) = gu.doc.as_mut() else { return };
        for e in d.take_events() {
            match e {
                GuestEvent::Loaded => {
                    let len = d.buffer().map_or(0, |b| b.rope().len_chars() as u64);
                    gu.caret = gu.caret.min(len);
                    gu.carets.reloaded(DOC);
                    gu.publisher.set(pres(gu.caret));
                    gu.publisher.remote_batch(DOC, true);
                }
                GuestEvent::Edited { chars, .. } => {
                    gu.caret = chars.iter().fold(gu.caret, map_pos);
                    gu.carets.edited(DOC, &chars);
                    gu.publisher.set(pres(gu.caret));
                    gu.publisher.remote_batch(DOC, !chars.is_empty());
                }
                GuestEvent::Reset { lost, .. } => self.stats.lost_changes += lost as u64,
                GuestEvent::ConvergenceFailure => self.stats.convergence_failures += 1,
                _ => {}
            }
        }
    }

    /// The end of a guest UI turn.
    pub fn guest_turn(&mut self, g: GuestId) {
        let i = self.gi(g);
        let mut outs = Vec::new();
        if let Some(d) = self.guests[i].doc.as_mut() {
            d.flush();
            outs = d.take_out();
        }
        self.guest_events(g);
        let never_ack = self.guests[i].never_ack;
        for m in outs {
            if never_ack && matches!(m, Msg::DocAck(_)) {
                continue;
            }
            self.send_up(g, m);
        }
        let live = self.guests[i].doc.as_ref().is_some_and(|d| d.is_live());
        let closed = self.guests[i].doc.is_none();
        if (live || closed)
            && let Some(p) = self.guests[i].publisher.take()
        {
            self.send_up(g, Msg::PresenceMine(msg::PresenceMine { presence: p }));
        }
    }

    pub fn guest_edit(&mut self, g: GuestId, f: impl FnOnce(&mut Buffer, u64) -> (Vec<TextEdit>, Option<u64>)) -> bool {
        let i = self.gi(g);
        let gu = &mut self.guests[i];
        let Some(b) = gu.doc.as_mut().and_then(|d| if d.is_live() { d.buffer_mut() } else { None }) else { return false };
        let before = b.rope().clone();
        let caret = gu.caret.min(before.len_chars() as u64);
        let (edits, set) = f(b, caret);
        let chars: Vec<CharEdit> = char_edits(&before, &edits);
        gu.caret = set.unwrap_or_else(|| chars.iter().fold(caret, map_pos)).min(b.rope().len_chars() as u64);
        gu.carets.edited(DOC, &chars);
        gu.publisher.set(pres(gu.caret));
        self.stats.local_edits += 1;
        self.guest_turn(g);
        true
    }

    pub fn guest_move(&mut self, g: GuestId, c: u64) {
        let i = self.gi(g);
        let gu = &mut self.guests[i];
        let Some(len) = gu.doc.as_ref().filter(|d| d.is_live()).and_then(|d| d.buffer()).map(|b| b.rope().len_chars() as u64) else { return };
        gu.caret = c.min(len);
        gu.publisher.set(pres(gu.caret));
        self.guest_turn(g);
    }

    // ------------------------------------------------------------------ connections

    pub fn disconnect(&mut self, g: GuestId) {
        let i = self.gi(g);
        if !self.guests[i].connected {
            return;
        }
        let l = &mut self.links[i];
        self.net.lost += (l.up.len() + l.down.len()) as u64;
        l.up.q.clear();
        l.down.q.clear();
        self.net.drops += 1;
        self.guests[i].connected = false;
        self.guests[i].disconnected_ever = true;
        self.host.doc.detach(g);
        if let Some(d) = self.guests[i].doc.as_mut() {
            d.detach();
        }
    }

    pub fn reconnect(&mut self, g: GuestId) {
        let i = self.gi(g);
        if self.guests[i].connected {
            return;
        }
        self.guests[i].connected = true;
        self.stats.resumes += 1;
        if let Some(d) = self.guests[i].doc.as_mut() {
            d.resume();
        }
        // Everything it missed of the others' presence comes again once the host has
        // resumed or resynced its document; its own presence goes again too.
        self.guests[i].publisher.resend();
        self.guest_turn(g);
    }

    // ------------------------------------------------------------------ quiescence

    /// Deliver everything until nothing is in flight and every participant's turn produced
    /// nothing. Faults are off while settling.
    pub fn settle(&mut self) -> Result<(), String> {
        for _ in 0..20_000 {
            if self.in_flight() == 0 {
                self.host_turn();
                for g in 1..=self.guests.len() as GuestId {
                    self.guest_turn(g);
                }
                if self.in_flight() == 0 {
                    return Ok(());
                }
            }
            let next = self.links.iter().flat_map(|l| l.up.q.first().into_iter().chain(l.down.q.first())).map(|x| x.0).min().unwrap_or(self.now);
            self.now = self.now.max(next);
            for g in 1..=self.guests.len() as GuestId {
                self.deliver(g, true, usize::MAX);
                self.deliver(g, false, usize::MAX);
            }
        }
        Err("the session did not settle".into())
    }

    /// Texts equal, structures consistent.
    pub fn check_converged(&self) -> Result<(), String> {
        let host = self.host.buf.text();
        self.host.buf.debug_check().map_err(|e| format!("host: {e}"))?;
        for gu in &self.guests {
            let Some(d) = gu.doc.as_ref() else { continue };
            if !d.is_live() {
                return Err(format!("guest {} is not live at quiescence: {:?}", gu.id, d.phase()));
            }
            let b = d.buffer().unwrap();
            b.debug_check().map_err(|e| format!("guest {}: {e}", gu.id))?;
            if b.text() != host {
                return Err(format!("guest {} differs from the host:\n host: {host:?}\nguest: {:?}", gu.id, b.text()));
            }
        }
        Ok(())
    }

    /// Every participant's view of every other live participant's caret is exact.
    pub fn check_presence(&self) -> Result<(), String> {
        let mut carets: Vec<(u8, u64, &RemoteCarets)> = vec![(0, self.host.caret, &self.host.carets)];
        for gu in &self.guests {
            if gu.doc.as_ref().is_some_and(|d| d.is_live()) {
                carets.push((gu.id, gu.caret, &gu.carets));
            }
        }
        for (r, _, rc) in &carets {
            for (x, xc, _) in &carets {
                if r == x {
                    continue;
                }
                let got = rc.get(*x).map(|p| p.sels.clone());
                if got != Some(vec![(*xc, *xc)]) {
                    return Err(format!("participant {r} sees {x}'s caret at {got:?}, it is at {xc}"));
                }
            }
        }
        Ok(())
    }

    pub fn resyncs(&self, g: GuestId, reason: ResyncReason) -> u64 {
        self.stats.resyncs.get(&(g, reason as u8)).copied().unwrap_or(0)
    }
}
