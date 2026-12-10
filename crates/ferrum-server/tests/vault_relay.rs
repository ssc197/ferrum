//! The Vault relay (protocol 17, capability `vault-relay`, quick keys
//! The server listens on a loopback port of its host and carries each accepted
//! connection's bytes to the editor, parsing and logging none of them; and the server's own
//! launch guard on the Vault address (`FERRUM_VAULT_URL`). The server under test is the real
//! binary over pipes; the editor's side is `ferrum_remote`'s client half. Every socket is a
//! `127.0.0.1` one this test opens or the relay under test listens on.
#![cfg(target_os = "linux")]

#[path = "../../ferrum-remote/tests/common/mod.rs"]
mod common;

use common::*;
use ferrum_remote::msg_types::*;
use ferrum_remote::*;
use ferrum_remote_proto::wire::Bytes;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SECS: Duration = Duration::from_secs(20);

fn server_bin() -> String {
    std::env::var("FERRUM_E2E_SERVER").unwrap_or_else(|_| env!("CARGO_BIN_EXE_ferrum-server").to_string())
}

// ---- every log line of this process (the server's stderr arrives as `server: ...`) ----------

struct Capture;

fn lines() -> &'static Mutex<Vec<String>> {
    static L: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(Vec::new()))
}

impl log::Log for Capture {
    fn enabled(&self, _m: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        lines().lock().unwrap().push(format!("{} {}", r.target(), r.args()));
    }
    fn flush(&self) {}
}

fn capture_logs() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        log::set_logger(&Capture).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
}

fn logged() -> String {
    lines().lock().unwrap().join("\n")
}

// ---- a server with a private home ----------------------------------------------------------

struct T {
    e: Env,
    _x: tempfile::TempDir,
    base: PathBuf,
    ws: PathBuf,
    home: PathBuf,
}

/// A server whose home, config and trash are in a temp dir, logging everything (`trace`),
/// with `extra` in its environment; `profile`: the login profile of that home.
fn setup(extra: &[(&str, &str)], profile: Option<&str>) -> T {
    capture_logs();
    let x = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(x.path()).unwrap();
    let (ws, home) = (base.join("ws"), base.join("home"));
    for d in [&ws, &home] {
        std::fs::create_dir_all(d).unwrap();
    }
    if let Some(p) = profile {
        std::fs::write(home.join(".profile"), p).unwrap();
    }
    let mut spec = SpawnSpec::direct(server_bin())
        .with_env("XDG_DATA_HOME", &base)
        .with_env("XDG_CONFIG_HOME", &base)
        .with_env("FERRUM_SERVER_LOG", "trace")
        // Hermetic login environment: `sh -l` reads only `$HOME/.profile`.
        .with_env("SHELL", "/bin/sh")
        .with_env("HOME", &home)
        .with_env("PATH", "/usr/bin:/bin");
    for (k, v) in extra {
        spec = spec.with_env(*k, *v);
    }
    T { e: Env::new(spec, None), _x: x, base, ws, home }
}

fn listen(t: &T, on: bool) -> VaultRelayState {
    t.e.conn.vault_relay_listen_blocking(on, SECS).unwrap()
}

fn connect(port: u16) -> TcpStream {
    let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(SECS)).unwrap();
    s
}

/// The connection was closed with nothing relayed: EOF or a reset, before any byte.
fn closed_unanswered(s: &mut TcpStream) -> bool {
    let mut b = [0u8; 64];
    match s.read(&mut b) {
        Ok(0) => true,
        Err(e) => matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe),
        Ok(_) => false,
    }
}

fn next_stream(rx: &crossbeam_channel::Receiver<VaultRelayStream>) -> VaultRelayStream {
    let mut s = rx.recv_timeout(SECS).expect("the relayed connection reaches the editor");
    s.set_read_timeout(Some(SECS));
    s
}

fn read_n(s: &mut impl Read, n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    s.read_exact(&mut v).unwrap();
    v
}

// ---- the relay ---------------------------------------------------------------------------

/// Bytes go both ways unchanged and in order (every byte value, more than one window), and
/// each side's end reaches the other.
#[test]
fn the_server_relays_a_loopback_connection_byte_for_byte() {
    let t = setup(&[], None);
    assert!(t.e.info.caps.iter().any(|c| c == version::CAP_VAULT_RELAY), "{:?}", t.e.info.caps);
    let rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let st = listen(&t, true);
    let port = st.port.expect("listening");
    assert_eq!(listen(&t, true).port, Some(port), "asking again keeps the port");
    let request: Vec<u8> = (0..=255u8).chain((0..1_300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)).collect();
    let response: Vec<u8> = request.iter().rev().map(|b| b ^ 0x5a).take(1_100_000).collect();
    let mut agent = connect(port);
    let mut w = agent.try_clone().unwrap();
    let req = request.clone();
    let writer = std::thread::spawn(move || w.write_all(&req).unwrap());
    let mut s = next_stream(&rx);
    assert_eq!(read_n(&mut s, request.len()), request, "the editor reads the agent's bytes as sent");
    writer.join().unwrap();
    let resp = response.clone();
    let reader = std::thread::spawn(move || {
        let mut got = Vec::new();
        agent.read_to_end(&mut got).unwrap();
        (agent, got)
    });
    s.write_all(&resp).unwrap();
    s.shutdown_write();
    let (agent, got) = reader.join().unwrap();
    assert!(got == response, "the agent reads the editor's bytes as sent, then EOF ({} of {} bytes)", got.len(), response.len());
    // the agent's end reaches the editor
    agent.shutdown(Shutdown::Write).unwrap();
    let mut b = [0u8; 8];
    assert_eq!(s.read(&mut b).unwrap(), 0);
    drop(s);
    t.e.finish();
}

/// The relay binds `127.0.0.1` only: no other address of the host reaches it.
#[test]
fn the_relay_listens_on_loopback_only() {
    let t = setup(&[], None);
    let _rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    // the kernel's own table: a listening row of that port, on 127.0.0.1 only, none in tcp6
    let rows = |file: &str| -> Vec<String> {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        text.lines()
            .skip(1)
            .filter_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                let (local, state) = (f.get(1)?, f.get(3)?);
                let (addr, p) = local.split_once(':')?;
                (*state == "0A" && u16::from_str_radix(p, 16).ok()? == port).then(|| addr.to_string())
            })
            .collect()
    };
    assert_eq!(rows("/proc/net/tcp"), vec!["0100007F".to_string()], "one listener, on 127.0.0.1");
    assert!(rows("/proc/net/tcp6").is_empty(), "no IPv6 listener");
    // another loopback address of this host (all of 127/8 is local on Linux) is refused
    let other: SocketAddr = format!("127.0.0.2:{port}").parse().unwrap();
    let r = TcpStream::connect_timeout(&other, Duration::from_secs(5));
    assert!(r.as_ref().is_err_and(|e| e.kind() == ErrorKind::ConnectionRefused), "127.0.0.2 reached the relay: {r:?}");
    drop(connect(port));
    t.e.finish();
}

/// At most 8 connections are relayed at once: a ninth is closed with nothing relayed (and
/// counted); once one ends, the next is relayed again.
#[test]
fn a_ninth_connection_is_closed() {
    let t = setup(&[], None);
    let rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    let mut agents = Vec::new();
    let mut streams = Vec::new();
    for i in 0..8u8 {
        let mut a = connect(port);
        a.write_all(&[i]).unwrap();
        let mut s = next_stream(&rx);
        assert_eq!(read_n(&mut s, 1), vec![i]);
        agents.push(a);
        streams.push(s);
    }
    let mut ninth = connect(port);
    let _ = ninth.write_all(b"ninth");
    assert!(closed_unanswered(&mut ninth), "the ninth connection is closed");
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "no channel for the ninth");
    assert_eq!(listen(&t, true).busy, 1);
    // one ends: a slot is free again
    drop(streams.remove(0));
    let end = Instant::now() + SECS;
    let mut s = loop {
        let mut a = connect(port);
        a.write_all(b"z").unwrap();
        if let Ok(mut s) = rx.recv_timeout(Duration::from_millis(500)) {
            s.set_read_timeout(Some(SECS));
            agents.push(a);
            break s;
        }
        assert!(Instant::now() < end, "a slot is given back when a relayed connection ends");
    };
    assert_eq!(read_n(&mut s, 1), b"z".to_vec());
    drop((streams, s, agents));
    t.e.finish();
}

/// A server that does not list `vault-relay` (an older one): the client half sends nothing
/// and says to reconnect; asked anyway, the server answers `UNSUPPORTED`.
#[test]
fn an_older_server_reports_no_capability() {
    let t = setup(&[("FERRUM_SERVER_WITHOUT_CAPS", "vault-relay")], None);
    assert!(!t.e.info.caps.iter().any(|c| c == "vault-relay"), "{:?}", t.e.info.caps);
    assert_eq!(t.e.conn.vault_relay_listen(true), None, "nothing is sent");
    let e = t.e.conn.vault_relay_listen_blocking(true, SECS).unwrap_err();
    assert!(e.contains("reconnect to update"), "{e}");
    let id = t.e.conn.next_id();
    let a = t.e.conn.call_blocking(id, Msg::VaultRelayListen(VaultRelayListen { id, on: true }), SECS);
    assert!(matches!(&a, Msg::Error(e) if e.code == code::UNSUPPORTED && e.id == id), "{a:?}");
    t.e.finish();
}

/// Nothing the relay carries appears in a log line: not the server's (at `trace`, read through
/// its stderr) and not this process's.
#[test]
fn the_server_logs_none_of_the_relayed_bytes() {
    let t = setup(&[], None);
    let rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    let mut agent = connect(port);
    let line = b"GET /k/zq7relaylinezq7 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    agent.write_all(line).unwrap();
    let mut s = next_stream(&rx);
    assert_eq!(read_n(&mut s, line.len()), line.to_vec());
    s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\nzq7answerzq7!!").unwrap();
    s.shutdown_write();
    let mut got = Vec::new();
    agent.read_to_end(&mut got).unwrap();
    assert!(got.ends_with(b"zq7answerzq7!!"));
    drop((agent, s));
    listen(&t, false);
    t.e.finish();
    // the server's last lines have arrived
    let end = Instant::now() + SECS;
    while !logged().contains("shutting down") {
        assert!(Instant::now() < end, "the server's log is read");
        std::thread::sleep(Duration::from_millis(20));
    }
    let all = logged();
    assert!(all.contains("vault relay: listening on 127.0.0.1:"), "the server's own log lines were captured");
    for needle in ["zq7relayline", "zq7answer", "GET /k/", "Content-Length"] {
        assert!(!all.contains(needle), "a relayed byte was logged ({needle})");
    }
}

fn ctx_switches(pid: u32) -> u64 {
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for t in rd.flatten() {
            let s = std::fs::read_to_string(t.path().join("status")).unwrap_or_default();
            for l in s.lines() {
                if let Some(v) = l.strip_prefix("voluntary_ctxt_switches:").or_else(|| l.strip_prefix("nonvoluntary_ctxt_switches:")) {
                    total += v.trim().parse::<u64>().unwrap_or(0);
                }
            }
        }
    }
    total
}

fn thread_names(pid: u32) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/task"))
        .map(|rd| rd.flatten().filter_map(|t| std::fs::read_to_string(t.path().join("comm")).ok()).map(|s| s.trim().to_string()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// While the relay listens and one relayed connection is open and quiet, the server does not
/// wake: one thread in `accept`, two blocked for the connection, no timer.
#[test]
fn nothing_wakes_while_the_relay_is_idle() {
    let t = setup(&[], None);
    let rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    let mut agent = connect(port);
    agent.write_all(b"x").unwrap();
    let mut s = next_stream(&rx);
    assert_eq!(read_n(&mut s, 1), b"x".to_vec());
    let pid = t.e.info.pid;
    // a new thread takes its name as it starts: wait for the names to settle
    let want = vec!["vault-relay-acc".to_string(), "vault-relay-in".into(), "vault-relay-out".into()];
    let end = Instant::now() + SECS;
    loop {
        let relay: Vec<String> = thread_names(pid).into_iter().filter(|n| n.starts_with("vault-relay")).collect();
        if relay == want {
            break;
        }
        assert!(Instant::now() < end, "relay threads: {relay:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1500));
    let a = ctx_switches(pid);
    std::thread::sleep(Duration::from_secs(4));
    let b = ctx_switches(pid);
    eprintln!("idle relay: {} context switches in 4 s", b - a);
    assert!(b - a <= 2, "the idle relay woke up {} times in 4 s", b - a);
    drop((agent, s));
    t.e.finish();
}

/// The caller's user is checked before a channel opens: another user's connection (the owner
/// lookup hooked to "another user") is closed with nothing relayed and counted.
#[test]
fn another_user_s_connection_is_closed_before_a_channel_opens() {
    let t = setup(&[("FERRUM_SERVER_TEST_HOOKS", "1"), ("FERRUM_SERVER_TEST_RELAY_OWNER", "other")], None);
    let rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    for _ in 0..10 {
        let mut a = connect(port);
        let _ = a.write_all(b"GET /k/x HTTP/1.1\r\n\r\n");
        assert!(closed_unanswered(&mut a), "another user's connection is closed");
    }
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "no channel opened");
    let st = listen(&t, true);
    assert_eq!((st.other, st.unknown, st.busy), (10, 0, 0), "counted, and no slot taken");
    t.e.finish();
}

/// On Linux a connection whose user cannot be told is refused the same way, counted apart.
#[test]
fn a_connection_whose_user_cannot_be_told_is_closed_on_linux() {
    let t = setup(&[("FERRUM_SERVER_TEST_HOOKS", "1"), ("FERRUM_SERVER_TEST_RELAY_OWNER", "unknown")], None);
    let rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    let mut a = connect(port);
    let _ = a.write_all(b"x");
    assert!(closed_unanswered(&mut a));
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "no channel opened");
    let st = listen(&t, true);
    assert_eq!((st.other, st.unknown), (0, 1));
    t.e.finish();
}

/// Told to stop, the relay closes its port and the open relayed connections.
#[test]
fn the_relay_stops_when_told() {
    let t = setup(&[], None);
    let rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    let mut agent = connect(port);
    agent.write_all(b"q").unwrap();
    let mut s = next_stream(&rx);
    assert_eq!(read_n(&mut s, 1), b"q".to_vec());
    assert_eq!(listen(&t, false).port, None);
    let r = TcpStream::connect(("127.0.0.1", port));
    assert!(r.as_ref().is_err_and(|e| e.kind() == ErrorKind::ConnectionRefused), "{r:?}");
    assert!(closed_unanswered(&mut agent));
    let mut b = [0u8; 4];
    assert_eq!(s.read(&mut b).unwrap(), 0, "the editor's stream ends too");
    t.e.finish();
}

fn relay_threads(pid: u32) -> Vec<String> {
    thread_names(pid).into_iter().filter(|n| n.starts_with("vault-relay")).collect()
}

fn wait_threads(pid: u32, want: &[&str], what: &str) {
    let end = Instant::now() + SECS;
    loop {
        let now = relay_threads(pid);
        if now.iter().map(String::as_str).eq(want.iter().copied()) {
            return;
        }
        assert!(Instant::now() < end, "{what}: relay threads {now:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The editor drops streams after reading a little of a large
/// upload (as the endpoint does when it answers `413`): each connection's threads end and
/// its queue is freed; nothing is left after `listen(false)` either.
#[test]
fn a_dropped_stream_frees_its_relay_threads() {
    let t = setup(&[], None);
    let rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    let pid = t.e.info.pid;
    let mut writers = Vec::new();
    for _ in 0..3 {
        let agent = connect(port);
        let mut w = agent.try_clone().unwrap();
        writers.push(std::thread::spawn(move || {
            let chunk = vec![9u8; 64 * 1024];
            for _ in 0..64 {
                if w.write_all(&chunk).is_err() {
                    break;
                }
            }
            drop(agent);
        }));
        let mut s = next_stream(&rx);
        read_n(&mut s, 100);
        // more than two windows are on their way
        std::thread::sleep(Duration::from_millis(200));
        drop(s);
    }
    wait_threads(pid, &["vault-relay-acc"], "after 3 dropped streams");
    for w in writers {
        w.join().unwrap();
    }
    assert_eq!(listen(&t, false).port, None);
    wait_threads(pid, &[], "after listen(false)");
    t.e.finish();
}

/// The agent half-closes first: the editor reads to EOF while
/// the channel lives on, and its answer still reaches the agent.
#[test]
fn the_agent_s_half_close_reaches_the_editor_and_the_answer_still_flows() {
    let t = setup(&[], None);
    let rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    let mut agent = connect(port);
    agent.write_all(b"request").unwrap();
    agent.shutdown(Shutdown::Write).unwrap();
    let mut s = next_stream(&rx);
    s.set_read_timeout(Some(Duration::from_secs(5)));
    let mut got = Vec::new();
    s.read_to_end(&mut got).expect("the agent's EOF reaches the editor");
    assert_eq!(got, b"request");
    assert!(s.gone().is_none(), "the channel lives on");
    s.write_all(b"answer").unwrap();
    s.shutdown_write();
    let mut back = Vec::new();
    agent.read_to_end(&mut back).unwrap();
    assert_eq!(back, b"answer");
    drop(s);
    t.e.finish();
}

// ---- the launch guard ----------------------------------------------------------------------

/// A 43-character token holding a leak-oracle word.
fn token(word: &str) -> String {
    let mut t = format!("{word}{}", "Q".repeat(43));
    t.truncate(43);
    t
}

fn url(port: u16, word: &str) -> String {
    format!("http://127.0.0.1:{port}/k/{}", token(word))
}

fn rp_of(p: &Path) -> RemotePath {
    rp(&p.to_string_lossy())
}

/// What the agent's process got: `has` (the variable is set), `same` (it equals `expected`),
/// `lower` (another spelling is set), `mark` (a login-profile variable, proving the login
/// environment was applied).
fn spawn_env(t: &T, env: Vec<(String, String)>, expected: &str) -> String {
    let want = t.base.join("expected");
    std::fs::write(&want, expected).unwrap();
    let script = format!(
        "echo \"has=${{FERRUM_VAULT_URL:+yes}} same=$( [ \"$FERRUM_VAULT_URL\" = \"$(cat {})\" ] && echo yes) lower=$(env | grep -c '^ferrum_vault_url=') mark=$FERRUM_LOGIN_MARK\"",
        want.display()
    );
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let o = OpenAgentChild {
        // `terminal: false`: the field came with terminal agents (protocol 19), added when `main` (this
        // test) was merged into that branch; this spawn is an ordinary agent, as before.
        program: AgentProgramW { name: "/bin/sh".into(), user_defined: true, terminal: false },
        expect: None,
        args: ["-c", script.as_str()].iter().map(|a| Bytes(a.as_bytes().to_vec())).collect(),
        env,
        env_programs: vec![],
        cwd: rp_of(&t.ws),
        root: rp_of(&t.ws),
        trusted: true,
        gate: Some(AgentGateW { tag: "claude-code claude-bridge".into(), accepted: None, once: false, decision: 0 }),
        host: 0,
        user_modes: Vec::new(),
    };
    let mut c = h.spawn(o, SECS).unwrap_or_else(|e| panic!("spawn: {e:?}"));
    let mut out = String::new();
    c.stdout.read_to_string(&mut out).unwrap();
    c.control.wait_exit();
    out.trim().to_string()
}

fn var(v: String) -> Vec<(String, String)> {
    vec![("FERRUM_VAULT_URL".to_string(), v)]
}

/// The server passes the variable only in its exact shape and only for the port of its own
/// relay listener (not listening: never), whatever the request says.
#[test]
fn the_server_passes_the_variable_only_for_its_own_relay_port() {
    let t = setup(&[], None);
    let _rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    // not listening: no port can be its own
    let early = url(49731, "zq7early");
    assert_eq!(spawn_env(&t, var(early.clone()), &early), "has= same= lower=0 mark=");
    let port = listen(&t, true).port.unwrap();
    let own = url(port, "zq7own");
    assert_eq!(spawn_env(&t, var(own.clone()), &own), "has=yes same=yes lower=0 mark=");
    let other = url(if port == 65535 { port - 1 } else { port + 1 }, "zq7other");
    assert_eq!(spawn_env(&t, var(other.clone()), &other), "has= same= lower=0 mark=", "another port");
    let bad = format!("{own}/");
    assert_eq!(spawn_env(&t, var(bad.clone()), &bad), "has= same= lower=0 mark=", "another shape");
    let lower = vec![("ferrum_vault_url".to_string(), own.clone())];
    assert_eq!(spawn_env(&t, lower, &own), "has= same= lower=0 mark=", "another spelling of the name");
    // stopped: its port is no longer its own
    listen(&t, false);
    assert_eq!(spawn_env(&t, var(own.clone()), &own), "has= same= lower=0 mark=", "after the relay stopped");
    t.e.finish();
}

/// A `FERRUM_VAULT_URL` in the remote user's login environment (and in the server's own) never
/// reaches an agent, in any spelling; the request's own value for the relay's port does.
#[test]
fn an_inherited_variable_on_the_remote_host_never_reaches_the_agent() {
    let stale = url(1, "zq7stale");
    let profile = format!("export FERRUM_VAULT_URL='{stale}'\nexport ferrum_vault_url='{stale}'\nexport FERRUM_LOGIN_MARK=fromprofile\n");
    let t = setup(&[("FERRUM_VAULT_URL", &stale)], Some(&profile));
    let _rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    // the login environment was captured (from the profile above)
    t.e.wait("login env", 30, || {
        let id = t.e.conn.next_id();
        match t.e.conn.call_blocking(id, Msg::EnvQuery(EnvQuery { id }), Duration::from_secs(5)) {
            Msg::EnvInfo(i) if i.login_env_error.as_deref() != Some("pending") => Some(()),
            _ => None,
        }
    });
    assert_eq!(spawn_env(&t, vec![], &stale), "has= same= lower=0 mark=fromprofile", "nothing inherited, not listening");
    let port = listen(&t, true).port.unwrap();
    assert_eq!(spawn_env(&t, vec![], &stale), "has= same= lower=0 mark=fromprofile", "nothing inherited, listening");
    let own = url(port, "zq7own");
    assert_eq!(spawn_env(&t, var(own.clone()), &own), "has=yes same=yes lower=0 mark=fromprofile", "the request's own value only");
    assert!(t.home.join(".profile").exists());
    t.e.finish();
}

/// No spelling of the variable, from the server's own
/// environment or the login environment, reaches any child of the server: an agent (`lower=`
/// now bites), a terminal.
#[test]
fn no_spelling_of_the_variable_is_inherited_by_any_child() {
    let stale = url(1, "zq7stale");
    let profile = format!("export Ferrum_Vault_Url='{stale}'\nexport FERRUM_LOGIN_MARK=fromprofile\n");
    let t = setup(&[("ferrum_vault_url", &stale), ("FERRUM_VAULT_URL", &stale)], Some(&profile));
    t.e.wait("login env", 30, || {
        let id = t.e.conn.next_id();
        match t.e.conn.call_blocking(id, Msg::EnvQuery(EnvQuery { id }), Duration::from_secs(5)) {
            Msg::EnvInfo(i) if i.login_env_error.as_deref() != Some("pending") => Some(()),
            _ => None,
        }
    });
    assert_eq!(spawn_env(&t, vec![], &stale), "has= same= lower=0 mark=fromprofile");
    // a terminal of the server: no spelling at all (exit 0 only when none)
    t.e.sh("test \"$(env | grep -ci '^ferrum_vault_url=')\" = 0 && test \"$FERRUM_LOGIN_MARK\" = fromprofile");
    t.e.finish();
}

/// A dropped variable is logged by its name, never by its value.
#[test]
fn the_dropped_variable_s_value_is_never_logged() {
    let t = setup(&[], None);
    let _rx = t.e.conn.vault_relay_accept(t.e.waker.clone());
    let port = listen(&t, true).port.unwrap();
    let dropped = url(if port == 1 { 2 } else { port - 1 }, "zq7dropvalue");
    let mut env = var(dropped.clone());
    env.push(("FERRUM_OTHER_NAME".into(), url(port, "zq7dropother")));
    assert_eq!(spawn_env(&t, env, &dropped), "has= same= lower=0 mark=");
    listen(&t, false);
    t.e.finish();
    let end = Instant::now() + SECS;
    while !logged().contains("shutting down") {
        assert!(Instant::now() < end, "the server's log is read");
        std::thread::sleep(Duration::from_millis(20));
    }
    let all = logged();
    let line = all.lines().find(|l| l.contains("environment variables dropped") && l.contains("FERRUM_VAULT_URL")).unwrap_or_else(|| panic!("the dropped name is logged:\n{all}"));
    assert!(line.contains("FERRUM_OTHER_NAME"), "{line}");
    for needle in ["zq7dropvalue", "zq7dropother", "/k/"] {
        assert!(!all.contains(needle), "a dropped value was logged ({needle})");
    }
}

/// `ferrum-server` has no vault code: no path from it, nor from the protocol or the client
/// half of the relay, to `ferrum-vault`, and the binary names nothing of it.
#[test]
fn the_server_does_not_link_the_vault() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let tree = |pkg: &str| std::process::Command::new(&cargo).args(["tree", "--offline", "--target", "all", "-p", pkg, "-i", "ferrum-vault"]).current_dir(env!("CARGO_MANIFEST_DIR")).output().expect("cargo tree");
    for pkg in ["ferrum-server", "ferrum-remote-proto", "ferrum-remote"] {
        let out = tree(pkg);
        assert!(!out.status.success(), "{pkg} links ferrum-vault: {}", String::from_utf8_lossy(&out.stdout));
        assert!(String::from_utf8_lossy(&out.stderr).contains("did not match any packages"), "{pkg}: {}", String::from_utf8_lossy(&out.stderr));
    }
    let bin = std::fs::read(server_bin()).unwrap();
    for needle in [&b"ferrum_vault"[..], b"ferrum-vault"] {
        assert!(!bin.windows(needle.len()).any(|w| w == needle), "the server binary names {}", String::from_utf8_lossy(needle));
    }
}
