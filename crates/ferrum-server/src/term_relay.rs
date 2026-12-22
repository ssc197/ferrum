//! The Vault address of a terminal (protocol 24, capability `vault-terminals`): one loopback
//! port of this host per Vault terminal, whose connections are carried, byte for byte, to the
//! editor's Vault over the link, as the agents' relay ([`crate::relay`]) carries theirs. As
//! there, this server has no key and parses nothing it relays.
//!
//! **One port, one terminal.** This server started the shell, so it knows by the port which
//! shell a caller must belong to, and needs nothing from the caller to tell. A port is bound
//! before the shell starts (its environment names it) and nothing is accepted before the shell
//! is identified by pid and start time: a connection made earlier waits in the backlog.
//!
//! **Who is let in** ([`Gate::judge`]), decided before a byte is read, before a slot is taken
//! and before a channel opens:
//!
//! 1. the connection must be of this user ([`loopback_peer::owner_of`]: the cheap question,
//!    which keeps another user's flood away from the second);
//! 2. every process that holds the client's socket must belong to the terminal's shell
//!    ([`peer_process::caller_of`]).
//!
//! Anything else, "cannot tell" included, is closed with nothing relayed. A system without the
//! check has no Vault terminals ([`available`]). The question is asked once per connection: a
//! program of the terminal that hands its open socket to another program later is not noticed.
//!
//! **Limits**: [`MAX_CONNECTIONS`] for all Vault terminals of the link together, apart from the
//! agents' relay, so neither can use up the other's. Channels open with `OpenVaultTermRelay`,
//! which names the terminal; the editor never takes one for an agent's.
//!
//! **The end.** The port closes and every connection ends when the shell exits, the terminal's
//! channel closes, the link drops or the server stops ([`TermRelays::stop`]). When the editor
//! says that the address is over (`TermVaultEnd`), new connections are closed but the port stays
//! taken while the shell lives, so that no other program of the host can take it and receive
//! what the terminal's programs still send there; connections already open are the editor's to
//! end (one may be carrying the answer that says why).

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::arithmetic_side_effects))]

use crate::host::Host;
use crate::relay::{Carrier, Conns, Counts, end_of, lock};
use ferrum_platform::loopback_peer::{self, Owner};
use ferrum_platform::peer_process::{self, Caller};
use ferrum_platform::process::ProcId;
use ferrum_remote_proto::Link;
use ferrum_remote_proto::msg::{self, Msg, VAULT_TERM_MAX_NAMES, VaultTermW};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Connections of all Vault terminals relayed at once; the next one is closed with nothing
/// relayed.
pub const MAX_CONNECTIONS: usize = 16;

/// Whether this system can tell which program connects.
pub fn available() -> bool {
    cfg!(target_os = "linux")
}

/// The refusals of `OpenTerminal.vault`; fixed, none names a value.
pub const NOT_HERE: &str = "refused: this host cannot tell which program uses a Vault terminal's address; nothing was started";
pub const NOT_PLAIN: &str = "refused: a Vault terminal cannot be a terminal in a chat or a terminal agent; nothing was started";
pub const BAD_VAULT: &str = "refused: not the address of a Vault terminal; nothing was started";
pub const NO_PORT: &str = "The Vault terminal was not started: no port could be opened for its address.";
pub const NO_SHELL: &str = "The Vault terminal was not started: its shell could not be identified.";

/// The port of a terminal whose shell has not started yet.
pub struct Bound {
    l: TcpListener,
    addr: SocketAddr,
}

/// Take a port for a terminal with `v`. None: no port.
pub fn bind() -> Option<Bound> {
    let l = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).ok()?;
    let addr = l.local_addr().ok()?;
    Some(Bound { l, addr })
}

impl Bound {
    /// The variables of the terminal: every name of `v` with its address on this port. None: `v`
    /// is malformed (a token or a path that could change what the address means, a name no
    /// environment holds).
    pub fn env(&self, v: &VaultTermW) -> Option<Vec<(String, String)>> {
        let url_safe = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
        let token = std::str::from_utf8(&v.token.0).ok().filter(|t| !t.is_empty() && t.len() <= 128 && t.as_bytes().iter().all(url_safe))?;
        if v.names.is_empty() || v.names.len() > VAULT_TERM_MAX_NAMES {
            return None;
        }
        let name_ok = |n: &str| !n.is_empty() && !n.bytes().any(|b| matches!(b, b'=' | 0));
        let path_ok = |p: &str| p.is_empty() || (p.starts_with('/') && p.bytes().all(|b| b.is_ascii_graphic()));
        v.names.iter().map(|(n, p)| (name_ok(n) && path_ok(p)).then(|| (n.clone(), format!("http://{}/k/{token}{p}", self.addr)))).collect()
    }
}

struct Listening {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    /// The editor ended the address (`TermVaultEnd`).
    over: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

/// The Vault terminals of one link, by their channel.
#[derive(Default)]
pub struct TermRelays {
    on: Mutex<HashMap<u32, Listening>>,
    conns: Conns,
    readers: Arc<Counts>,
}

impl TermRelays {
    /// Let the programs of `shell` in on `b`, for the terminal on channel `terminal`. False: it
    /// could not start, or the link is gone (nothing listens then).
    pub fn start(&self, host: &Arc<Host>, link: &Link, terminal: u32, b: Bound, shell: ProcId) -> bool {
        let (stop, over) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let carrier = Carrier {
            host: host.clone(),
            link: link.clone(),
            stop: stop.clone(),
            conns: self.conns.clone(),
            readers: self.readers.clone(),
            next: host.vault_relay.channel_numbers(),
            max: MAX_CONNECTIONS,
            of: terminal,
        };
        let Bound { l, addr } = b;
        let gate = Gate { addr, shell };
        let o = over.clone();
        let Ok(accept) = std::thread::Builder::new().name("vault-term-accept".into()).spawn(move || run(&l, &carrier, &gate, &o)) else { return false };
        lock(&self.on).insert(terminal, Listening { addr, stop, over, accept: Some(accept) });
        log::info!("vault terminal: listening on {addr}");
        // the link's end stops what is in `on`: one of the two sees this one
        if link.is_closed() {
            self.stop(terminal, false);
            return false;
        }
        true
    }

    /// The editor ended the address: nothing new is relayed, the port stays taken.
    pub fn over(&self, terminal: u32) {
        if let Some(l) = lock(&self.on).get(&terminal) {
            l.over.store(true, Ordering::SeqCst);
        }
    }

    /// Close the port of `terminal` and end its connections (idempotent). `join`: wait for the
    /// accept thread; never on the link's reader thread.
    pub fn stop(&self, terminal: u32, join: bool) {
        // (the lock is not held while the thread is joined)
        let Some(mut l) = lock(&self.on).remove(&terminal) else { return };
        l.stop.store(true, Ordering::SeqCst);
        // wake `accept`: its thread sees the flag and drops the socket
        match TcpStream::connect_timeout(&l.addr, Duration::from_secs(2)) {
            Ok(s) => {
                drop(s);
                if join && let Some(h) = l.accept.take() {
                    let _ = h.join();
                }
            }
            Err(e) => log::warn!("vault terminal: cannot wake the accept thread: {}", e.kind()),
        }
        end_of(&self.conns, terminal);
        log::info!("vault terminal: stopped");
    }

    pub fn stop_all(&self, join: bool) {
        let all: Vec<u32> = lock(&self.on).keys().copied().collect();
        for t in all {
            self.stop(t, join);
        }
    }

    #[cfg(test)]
    fn port(&self, terminal: u32) -> Option<u16> {
        lock(&self.on).get(&terminal).map(|l| l.addr.port())
    }
}

/// Who may use one terminal's port.
struct Gate {
    addr: SocketAddr,
    shell: ProcId,
}

impl Gate {
    fn judge(&self, peer: SocketAddr) -> Caller {
        match loopback_peer::owner_of(peer, self.addr) {
            Owner::Me => peer_process::caller_of(peer, self.addr, self.shell),
            Owner::Other => Caller::Stranger,
            Owner::Unknown => Caller::Unknown,
        }
    }
}

fn run(l: &TcpListener, carrier: &Carrier, gate: &Gate, over: &AtomicBool) {
    let open = Msg::OpenVaultTermRelay(msg::OpenVaultTermRelay { terminal: carrier.of, port: gate.addr.port() });
    loop {
        let r = l.accept();
        if carrier.stopped() {
            return;
        }
        let (s, peer) = match r {
            Ok(x) => x,
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset) => continue,
            Err(e) => {
                // out of descriptors and the like: back off a little, only while failing
                log::warn!("vault terminal: accept failed: {}", e.kind());
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let why = if over.load(Ordering::SeqCst) {
            Some("its address is over")
        } else {
            match gate.judge(peer) {
                Caller::Belongs => None,
                Caller::Stranger => Some("not a program of the terminal"),
                Caller::Unknown => Some("could not tell which program"),
            }
        };
        if let Some(why) = why {
            // never the peer, never a byte
            log::info!("vault terminal: closed a connection: {why}");
            let _ = s.shutdown(Shutdown::Both);
            continue;
        }
        // asked again: it may have ended while the caller was looked up
        if over.load(Ordering::SeqCst) {
            let _ = s.shutdown(Shutdown::Both);
            continue;
        }
        if !carrier.carry(s, &open) {
            log::info!("vault terminal: closed a connection: too many at once");
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crossbeam_channel::{Receiver, unbounded};
    use ferrum_remote_proto::wire::Opaque;
    use ferrum_remote_proto::{Handler, LinkOptions};
    use std::io::{Read, Write};
    use std::time::Instant;

    struct Recorder(crossbeam_channel::Sender<(u32, Msg)>);
    impl Handler for Recorder {
        fn message(&self, link: &Link, chan: u32, m: Msg, size: u32) {
            link.consumed(chan, size);
            let _ = self.0.send((chan, m));
        }
        fn closed(&self, _reason: &str) {}
    }

    struct T {
        host: Arc<Host>,
        link: Link,
        peer: Link,
        editor: TcpStream,
        rx: Receiver<(u32, Msg)>,
    }

    fn t() -> T {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let editor = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (server, _) = l.accept().unwrap();
        let (host, _shutdown) = Host::for_tests();
        let link = Link::start(server.try_clone().unwrap(), server, host.handler(), LinkOptions::default()).unwrap();
        host.set_link(link.clone());
        let (tx, rx) = unbounded();
        let peer = Link::start(editor.try_clone().unwrap(), editor.try_clone().unwrap(), Arc::new(Recorder(tx)), LinkOptions::default()).unwrap();
        T { host, link, peer, editor, rx }
    }

    fn me() -> ProcId {
        peer_process::identify(std::process::id()).unwrap()
    }

    impl T {
        fn start(&self, terminal: u32, shell: ProcId) -> u16 {
            assert!(self.host.term_relays.start(&self.host, &self.link, terminal, bind().unwrap(), shell));
            self.host.term_relays.port(terminal).unwrap()
        }
        /// The next channel opened: (its id, its terminal, its port).
        fn opened(&self) -> (u32, u32, u16) {
            loop {
                match self.rx.recv_timeout(Duration::from_secs(10)).expect("a channel opens") {
                    (c, Msg::OpenVaultTermRelay(o)) => return (c, o.terminal, o.port),
                    (_, Msg::OpenVaultRelay(_)) => panic!("an agent's channel"),
                    _ => {}
                }
            }
        }
        fn none_opened(&self) {
            assert!(!self.rx.try_iter().any(|(_, m)| matches!(m, Msg::OpenVaultTermRelay(_) | Msg::OpenVaultRelay(_))));
        }
    }

    fn connect(port: u16) -> TcpStream {
        let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s
    }

    fn closed(s: &mut TcpStream) -> bool {
        match s.read(&mut [0u8; 8]) {
            Ok(0) => true,
            Err(e) => matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe),
            Ok(_) => false,
        }
    }

    fn refused(port: u16) {
        let end = Instant::now() + Duration::from_secs(5);
        while TcpStream::connect(("127.0.0.1", port)).is_ok() {
            assert!(Instant::now() < end, "still listening");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_caller_of_the_shell_is_carried_with_its_terminal_named() {
        let t = t();
        let port = t.start(7, me());
        let mut s = connect(port);
        s.write_all(b"hello").unwrap();
        let (chan, terminal, p) = t.opened();
        assert_eq!((terminal, p), (7, port));
        t.peer.send(chan, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b"hi".to_vec()) }));
        let mut b = [0u8; 2];
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"hi");
        t.host.term_relays.stop(7, true);
        assert!(closed(&mut s));
        refused(port);
    }

    #[test]
    fn a_stranger_and_an_unknown_shell_get_nothing_and_open_no_channel() {
        let t = t();
        let mut other = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
        // this process is no program of that shell
        let a = t.start(1, peer_process::identify(other.id()).unwrap());
        // the pid is right, the start is not: another process had it
        let b = t.start(2, ProcId { start: me().start + 1, ..me() });
        // a shell that is gone
        let mut gone = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let shell = peer_process::identify(gone.id()).unwrap();
        gone.kill().unwrap();
        gone.wait().unwrap();
        let c = t.start(3, shell);
        for port in [a, b, c] {
            assert!(closed(&mut connect(port)));
        }
        t.none_opened();
        let _ = other.kill();
        let _ = other.wait();
        t.host.term_relays.stop_all(true);
    }

    /// The terminals' limit and the agents' are apart, and one limit holds over all terminals.
    #[test]
    fn terminals_and_agents_have_limits_of_their_own() {
        let t = t();
        let (a, b) = (t.start(1, me()), t.start(2, me()));
        let mut held: Vec<TcpStream> = (0..MAX_CONNECTIONS).map(|i| connect(if i % 2 == 0 { a } else { b })).collect();
        let mut ids: Vec<u32> = (0..MAX_CONNECTIONS).map(|_| t.opened().0).collect();
        for port in [a, b] {
            assert!(closed(&mut connect(port)), "one more is closed");
        }
        let agents = match crate::relay::listen(&t.host, &t.link, &msg::VaultRelayListen { id: 1, on: true }) {
            Msg::VaultRelayListening(l) => l.port,
            other => panic!("{other:?}"),
        };
        for _ in 0..crate::relay::MAX_CONNECTIONS {
            held.push(connect(agents));
            loop {
                let (c, m) = t.rx.recv_timeout(Duration::from_secs(10)).expect("an agent's channel opens beside them");
                if matches!(m, Msg::OpenVaultRelay(_)) {
                    ids.push(c);
                    break;
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), MAX_CONNECTIONS + crate::relay::MAX_CONNECTIONS, "no channel id twice");
        // the agents' stop leaves the terminals', and one terminal's stop the other's
        t.host.vault_relay.stop(true);
        t.host.term_relays.stop(1, true);
        let mut s = connect(b);
        s.write_all(b"x").unwrap();
        assert_eq!(t.opened().1, 2);
        t.host.term_relays.stop_all(true);
        assert!(closed(&mut s));
    }

    /// An address that is over relays nothing new and keeps its port.
    #[test]
    fn an_address_that_is_over_keeps_its_port_and_relays_nothing() {
        let t = t();
        let port = t.start(1, me());
        let mut before = connect(port);
        let (chan, ..) = t.opened();
        t.host.term_relays.over(1);
        assert!(closed(&mut connect(port)));
        assert!(TcpListener::bind(("127.0.0.1", port)).is_err(), "nobody else gets the port");
        t.none_opened();
        // the open one gets its last answer
        t.peer.send(chan, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b"why".to_vec()) }));
        let mut b = [0u8; 3];
        before.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"why");
        t.host.term_relays.stop(1, true);
    }

    #[test]
    fn the_ports_close_when_the_link_drops() {
        let t = t();
        let port = t.start(1, me());
        let mut s = connect(port);
        t.opened();
        t.editor.shutdown(Shutdown::Both).unwrap();
        assert!(closed(&mut s));
        refused(port);
        // and none opens on a link that is gone
        let end = Instant::now() + Duration::from_secs(5);
        while !t.link.is_closed() {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        assert!(!t.host.term_relays.start(&t.host, &t.link, 2, bind().unwrap(), me()));
        assert_eq!(t.host.term_relays.port(2), None);
    }

    #[test]
    fn the_variables_hold_the_address_and_a_malformed_one_is_refused() {
        let b = bind().unwrap();
        let v = |token: &str, names: &[(&str, &str)]| VaultTermW { token: Opaque(token.as_bytes().to_vec()), names: names.iter().map(|(n, p)| (n.to_string(), p.to_string())).collect() };
        let at = format!("http://127.0.0.1:{}/k/Tok-_1", b.addr.port());
        assert_eq!(b.env(&v("Tok-_1", &[("A", ""), ("B", "/stripe")])).unwrap(), vec![("A".to_string(), at.clone()), ("B".to_string(), format!("{at}/stripe"))]);
        for bad in [v("", &[("A", "")]), v("a/b", &[("A", "")]), v("a", &[]), v("a", &[("", "")]), v("a", &[("A=B", "")]), v("a", &[("A\0", "")]), v("a", &[("A", "x")]), v("a", &[("A", "/x y")])] {
            assert!(b.env(&bad).is_none(), "{bad:?}");
        }
    }
}
