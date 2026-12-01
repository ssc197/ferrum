//! The SSH transport at the dialer: `Join::start_ssh` runs a
//! program whose stdio is the stream (here a shell standing in for `ssh -W`), and a failure
//! before admission is explained by how that program ended (exit 255 and its stderr, as
//! ssh reports its own failures).
#![cfg(unix)]

use ferrum_collab::keys::{Secret, SessionId};
use ferrum_collab::net::admit::JoinRequest;
use ferrum_collab::net::dialer::{Join, JoinConfig, JoinError, JoinEvent};
use ferrum_collab::net::limits::{Limits, ManualClock};
use ferrum_collab::net::listener::{Decision, HostConfig, HostEvent, Listener};
use ferrum_collab::net::ssh::SshRoute;
use ferrum_remote_proto::version::{MIN_COMPATIBLE, PROTOCOL_VERSION};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn cfg(session: SessionId, secret: Secret) -> JoinConfig {
    JoinConfig {
        addrs: Vec::new(),
        session,
        secret,
        request: JoinRequest { proto: PROTOCOL_VERSION, min_compat: MIN_COMPATIBLE, version: "test".into(), name: "Viassh".into(), resume: None },
        connect_timeout: Duration::from_secs(5),
        bind: None,
    }
}

fn route(program: &str, script: &str, port: u16) -> SshRoute {
    SshRoute { dest: "devbox".into(), port, program: PathBuf::from(program), args: vec!["-c".into(), script.into()], handshake_timeout: Duration::from_secs(20) }
}

fn outcome(j: &Join) -> Result<u32, JoinError> {
    let t = Instant::now();
    loop {
        for ev in j.poll() {
            match ev {
                JoinEvent::Accepted(x) => return Ok(x.security_code),
                JoinEvent::Failed(e) => return Err(e),
                JoinEvent::Connected { .. } => {}
            }
        }
        assert!(t.elapsed() < Duration::from_secs(30), "no outcome");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn ssh_that_needs_the_user_asks_for_the_sign_in() {
    let script = "cat >/dev/null & echo 'devbox: Permission denied (publickey,password).' >&2; exit 255";
    let j = Join::start_ssh(cfg(SessionId::generate(), Secret::generate()), route("/bin/sh", script, 4000), Arc::new(|| {}));
    match outcome(&j) {
        Err(JoinError::SshSignIn(why)) => assert!(why.contains("Permission denied"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn ssh_failures_are_reported_with_ssh_s_message() {
    let script = "echo 'ssh: connect to host devbox port 22: Connection refused' >&2; exit 255";
    let j = Join::start_ssh(cfg(SessionId::generate(), Secret::generate()), route("/bin/sh", script, 4000), Arc::new(|| {}));
    match outcome(&j) {
        Err(e @ JoinError::Ssh(_)) => assert!(e.to_string().contains("Connection refused") && e.to_string().contains("through ssh"), "{e}"),
        other => panic!("{other:?}"),
    }
    // A missing program is a failure too, not a hang.
    let j = Join::start_ssh(cfg(SessionId::generate(), Secret::generate()), route("/nonexistent/ssh", "", 4000), Arc::new(|| {}));
    assert!(matches!(outcome(&j), Err(JoinError::Ssh(_))));
}

/// The stream through a child's stdio (bash's `/dev/tcp` standing in for `ssh -W`): the
/// same handshake, the host's approval, the same security code on both sides; the end of the
/// child is the end of the stream.
#[test]
fn a_join_through_a_child_s_stdio() {
    if !std::path::Path::new("/bin/bash").exists() {
        eprintln!("no bash: skipped");
        return;
    }
    let (session, secret) = (SessionId::generate(), Secret::generate());
    let l = Listener::start(
        HostConfig { bind: "127.0.0.1:0".parse().unwrap(), session, secret: secret.clone(), host_name: "Hostess".into(), limits: Limits::default(), clock: Arc::new(ManualClock::default()) },
        Arc::new(|| {}),
    )
    .unwrap();
    let port = l.local_addr().port();
    let script = format!("exec 3<>/dev/tcp/127.0.0.1/{port}; cat <&3 & exec cat >&3");
    let j = Join::start_ssh(cfg(session, secret), route("/bin/bash", &script, port), Arc::new(|| {}));
    let t = Instant::now();
    let (ticket, host_code) = loop {
        let hit = l.poll().into_iter().find_map(|e| match e {
            HostEvent::JoinRequested(t) => Some((t.id, t.security_code)),
            _ => None,
        });
        if let Some(x) = hit {
            break x;
        }
        assert!(t.elapsed() < Duration::from_secs(30), "no request");
        std::thread::sleep(Duration::from_millis(5));
    };
    l.decide(ticket, Decision::Accept);
    let code = outcome(&j).expect("admitted through the child's stdio");
    assert_eq!(code, host_code, "the security codes match");
    l.stop();
}

/// Over ssh the guest's handshake has a deadline too. A route whose
/// far end never answers (here a child that reads and says nothing, as `ssh -W` to a port
/// that accepts and stays silent) ends the attempt, and ssh with it, at the deadline.
#[test]
fn a_silent_host_through_ssh_times_out() {
    let mut r = route("/bin/sh", "cat >/dev/null; sleep 30", 4000);
    r.handshake_timeout = Duration::from_millis(600);
    let t = Instant::now();
    let j = Join::start_ssh(cfg(SessionId::generate(), Secret::generate()), r, Arc::new(|| {}));
    match outcome(&j) {
        Err(e) => assert!(e.to_string().contains("did not answer"), "{e}"),
        Ok(_) => panic!("admitted"),
    }
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}
