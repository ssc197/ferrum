//! Vault terminals on the host (protocol 24, capability `vault-terminals`): the real server
//! binary over pipes, `ferrum_remote`'s client half as the editor, `/bin/bash` as the terminal's
//! shell and `/dev/tcp` as its programs. What the editor answers here is this test's own text; no
//! vault is involved.
#![cfg(target_os = "linux")]

#[path = "../../ferrum-remote/tests/common/mod.rs"]
mod common;

use common::*;
use crossbeam_channel::{Receiver, unbounded};
use ferrum_remote::msg_types::*;
use ferrum_remote::*;
use ferrum_remote_proto::wire::Opaque;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const SECS: Duration = Duration::from_secs(20);
const TOKEN: &str = "zq7token_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

struct T {
    e: Env,
    _x: tempfile::TempDir,
    base: PathBuf,
}

/// A server with a private home; `extra` in its environment, `profile` its login profile.
fn setup(extra: &[(&str, &str)], profile: &str) -> T {
    let x = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(x.path()).unwrap();
    std::fs::write(base.join(".profile"), profile).unwrap();
    let bin = std::env::var("FERRUM_E2E_SERVER").unwrap_or_else(|_| env!("CARGO_BIN_EXE_ferrum-server").to_string());
    let mut spec = SpawnSpec::direct(bin).with_env("XDG_DATA_HOME", &base).with_env("XDG_CONFIG_HOME", &base).with_env("SHELL", "/bin/sh").with_env("HOME", &base).with_env("PATH", "/usr/bin:/bin");
    for (k, v) in extra {
        spec = spec.with_env(*k, *v);
    }
    T { e: Env::new(spec, None), _x: x, base }
}

fn names() -> Vec<(String, String)> {
    vec![("FERRUM_VAULT_URL".into(), String::new()), ("STRIPE_BASE_URL".into(), "/stripe".into())]
}

impl T {
    /// A Vault terminal running `script`, and its programs' connections.
    fn open(&self, token: &str, script: &str) -> (RemoteTerminal, Receiver<TermStream>) {
        let (tx, rx) = unbounded();
        let cfg = RemoteTerminalConfig {
            shell: Some("/bin/bash".into()),
            args: vec!["--norc".into(), "--noprofile".into(), "-c".into(), script.replace("DIR", &self.base.display().to_string())],
            vault: Some(RemoteTermVault { token: token.into(), names: names(), streams: tx }),
            ..Default::default()
        };
        (RemoteTerminal::spawn(&self.e.conn, cfg, self.e.waker.clone()), rx)
    }
    fn file(&self, name: &str) -> String {
        let end = Instant::now() + SECS;
        loop {
            if let Ok(s) = std::fs::read_to_string(self.base.join(name))
                && s.ends_with('\n')
            {
                return s.trim_end().to_string();
            }
            assert!(Instant::now() < end, "{name} was not written");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn go(&self, name: &str) {
        std::fs::write(self.base.join(name), "").unwrap();
    }
}

/// `ask PATH OUT`: a request to the terminal's address, the answer's bytes (`none` when there are
/// none) as a line in OUT; `await FILE`: wait for it.
const LIB: &str = r#"
at=${FERRUM_VAULT_URL#http://}; at=${at%%/*}
await() { while [ ! -e "DIR/$1" ]; do sleep 0.02; done; }
ask() { a=none; if exec 3<>"/dev/tcp/${at%:*}/${at#*:}"; then { printf 'GET %s\n' "$1" >&3; } 2>/dev/null; a=$(cat <&3 2>/dev/null); exec 3<&-; else a=refused; fi 2>/dev/null; echo "${a:-none}" >"DIR/$2.part"; mv "DIR/$2.part" "DIR/$2"; }
trap '' PIPE HUP
echo "$FERRUM_VAULT_URL" >DIR/url
"#;

fn with_lib(s: &str) -> String {
    format!("{LIB}{s}\n")
}

fn port_of(url: &str) -> u16 {
    url.strip_prefix("http://127.0.0.1:").and_then(|u| u.split('/').next()).and_then(|p| p.parse().ok()).unwrap_or_else(|| panic!("{url}"))
}

/// Take the next connection, read its line, answer `with`.
fn answer(rx: &Receiver<TermStream>, with: &str) -> (String, u16) {
    let (mut s, port) = rx.recv_timeout(SECS).expect("the terminal's connection reaches the editor");
    s.set_read_timeout(Some(SECS));
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while s.read(&mut b).unwrap() == 1 && b[0] != b'\n' {
        line.push(b[0]);
    }
    s.write_all(with.as_bytes()).unwrap();
    s.shutdown_write();
    (String::from_utf8(line).unwrap(), port)
}

/// What this test's own process, started by no terminal, gets at `port`.
fn outside(port: u16) -> &'static str {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else { return "refused" };
    s.set_read_timeout(Some(SECS)).unwrap();
    let _ = s.write_all(b"GET /x\n");
    match s.read(&mut [0u8; 8]) {
        Ok(0) => "closed",
        Err(e) if e.kind() == ErrorKind::ConnectionReset => "closed",
        other => panic!("{other:?}"),
    }
}

fn wait_refused(port: u16) {
    let end = Instant::now() + SECS;
    while outside(port) != "refused" {
        assert!(Instant::now() < end, "the port is still open");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn failed(t: &T, term: &mut RemoteTerminal) -> String {
    t.e.wait("the refusal", 20, || {
        term.poll().into_iter().find_map(|e| match e {
            RemoteTermEvent::Failed(m) => Some(m),
            RemoteTermEvent::Started { .. } => panic!("it started"),
            _ => None,
        })
    })
}

#[test]
fn the_shell_s_programs_are_relayed_and_nobody_else_s() {
    // (a value of the same name in the login profile does not win)
    let t = setup(&[], "export STRIPE_BASE_URL=http://elsewhere FERRUM_VAULT_URL=http://elsewhere\n");
    assert!(t.e.info.caps.iter().any(|c| c == version::CAP_VAULT_TERMINALS));
    let (_a, rx) = t.open(TOKEN, &with_lib("echo \"$STRIPE_BASE_URL\" >DIR/named; await go; ask /own own; bash -c 'exec 3<>/dev/tcp/'${at%:*}/${at#*:}'; echo child >&3; cat <&3 >DIR/child'; await end"));
    let url = t.file("url");
    let port = port_of(&url);
    assert_eq!((url.clone(), t.file("named")), (format!("http://127.0.0.1:{port}/k/{TOKEN}"), format!("http://127.0.0.1:{port}/k/{TOKEN}/stripe")));
    assert_eq!(outside(port), "closed");
    // another terminal's program, of the same server
    let (_b, other) = t.open("other", &with_lib(&format!("at=127.0.0.1:{port}; ask /theirs theirs; await end")));
    assert_eq!(t.file("theirs"), "none");
    // a plain terminal's
    t.e.sh(&format!("exec 3<>/dev/null; bash -c 'exec 3<>/dev/tcp/127.0.0.1/{port}; cat <&3' >{}/plain 2>/dev/null; echo . >>{0}/plain", t.base.display()));
    assert_eq!(t.file("plain"), ".");
    assert!(rx.try_recv().is_err() && other.try_recv().is_err(), "no stranger's connection crossed the link");
    t.go("go");
    assert_eq!(answer(&rx, "read\n"), ("GET /own".into(), port));
    assert_eq!(t.file("own"), "read");
    assert_eq!(answer(&rx, "read too\n").0, "child", "a child of the shell");
    assert_eq!(t.file("child"), "read too");
    assert!(other.try_recv().is_err());
    t.go("end");
}

/// The shell gone, whatever it left running: the port is closed; so it is when the tab closes and
/// when the link drops.
#[test]
fn the_port_closes_with_the_shell_the_channel_and_the_link() {
    let t = setup(&[], "");
    let (_a, _rx) = t.open(TOKEN, &with_lib("(await late; ask /late left) & exit 3"));
    let port = port_of(&t.file("url"));
    wait_refused(port);
    t.go("late");
    assert_eq!(t.file("left"), "refused");
    std::fs::remove_file(t.base.join("url")).unwrap();
    let (b, rx) = t.open(TOKEN, &with_lib("await end"));
    let port = port_of(&t.file("url"));
    assert_eq!(outside(port), "closed");
    drop(b);
    wait_refused(port);
    assert!(rx.recv_timeout(SECS).is_err_and(|e| e.is_disconnected()), "the receiver ends with the terminal");
    std::fs::remove_file(t.base.join("url")).unwrap();
    let (_c, rx) = t.open(TOKEN, &with_lib("await end"));
    let port = port_of(&t.file("url"));
    t.e.conn.kill();
    wait_refused(port);
    assert!(rx.recv_timeout(SECS).is_err_and(|e| e.is_disconnected()), "and with the connection");
}

/// The editor ends the address: nothing new is relayed, the port stays taken until the shell ends.
#[test]
fn an_address_that_is_over_is_closed_and_its_port_kept() {
    let t = setup(&[], "");
    let (a, rx) = t.open(TOKEN, &with_lib("ask /1 first; await go; ask /2 second; await end"));
    assert_eq!(answer(&rx, "one\n").0, "GET /1");
    let port = port_of(&t.file("url"));
    a.vault_closer().unwrap().close();
    assert!(t.e.conn.ping_blocking(1, SECS).is_some());
    t.go("go");
    assert_eq!(t.file("second"), "none");
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_err());
    assert!(rx.try_recv().is_err());
    t.go("end");
    wait_refused(port);
}

/// Nothing starts, and no port opens, for a request that is not a plain terminal's or is malformed.
#[test]
fn a_mixed_or_malformed_request_starts_nothing() {
    let t = setup(&[], "");
    let plain = |token: &str, names: Vec<(String, String)>| OpenTerminal {
        shell: Some("/bin/sh".into()),
        args: vec!["-c".into(), format!("echo ran >{}/ran", t.base.display())],
        cwd: None,
        env: vec![],
        cols: 80,
        rows: 24,
        scrollback: 10,
        osc52: 0,
        visibility: 0,
        agent_host: 0,
        expect: None,
        gate: None,
        notify: false,
        expect_launch: Default::default(),
        chat: false,
        vault: Some(VaultTermW { token: Opaque(token.as_bytes().to_vec()), names }),
    };
    for o in [
        OpenTerminal { chat: true, ..plain(TOKEN, names()) },
        OpenTerminal { agent_host: 1, ..plain(TOKEN, names()) },
        plain("a/../b", names()),
        plain(TOKEN, vec![]),
        plain(TOKEN, vec![("X".into(), "@evil/".into())]),
    ] {
        let mut term = RemoteTerminal::open(&t.e.conn, o, t.e.waker.clone());
        let why = failed(&t, &mut term);
        assert!(why.starts_with("refused: ") && !why.contains(TOKEN), "{why}");
    }
    assert!(!t.base.join("ran").exists());
}

/// Without the capability the server is as an older one: the client sends it nothing.
#[test]
fn an_older_server_starts_no_vault_terminal() {
    let t = setup(&[("FERRUM_SERVER_WITHOUT_CAPS", version::CAP_VAULT_TERMINALS)], "");
    assert!(!t.e.info.caps.iter().any(|c| c == version::CAP_VAULT_TERMINALS));
    let (mut a, _rx) = t.open(TOKEN, "echo ran >DIR/ran");
    assert_eq!(failed(&t, &mut a), term::NO_VAULT_CAPABILITY);
    t.e.sh("true");
    assert!(!t.base.join("ran").exists());
}
