//! The server's own guard on agent requests: crafted spawn
//! and read requests, as a confused or compromised client link would send them. Each test
//! asserts what the server enforces itself, whatever the client says.
#![cfg(unix)]

#[path = "../../ferrum-remote/tests/common/mod.rs"]
mod common;

use common::*;
use ferrum_agent::project_config;
use ferrum_remote::msg_types::*;
use ferrum_remote::*;
use ferrum_remote_proto::wire::Bytes;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn server_bin() -> String {
    std::env::var("FERRUM_E2E_SERVER").unwrap_or_else(|_| env!("CARGO_BIN_EXE_ferrum-server").to_string())
}

struct T {
    e: Env,
    _x: tempfile::TempDir,
    base: PathBuf,
    ws: PathBuf,
    bin: PathBuf,
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn setup() -> T {
    let x = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(x.path()).unwrap();
    let (ws, bin, home) = (base.join("ws"), base.join("bin"), base.join("home"));
    for d in [&ws, &bin, &home] {
        std::fs::create_dir_all(d).unwrap();
    }
    let spec = SpawnSpec::direct(server_bin())
        .with_env("XDG_DATA_HOME", &base)
        .with_env("XDG_CONFIG_HOME", &base)
        .with_env("SHELL", "/bin/sh")
        .with_env("HOME", &home)
        .with_env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
    T { e: Env::new(spec, None), _x: x, base, ws, bin }
}

fn rp_of(p: &Path) -> RemotePath {
    rp(&p.to_string_lossy())
}

fn open(t: &T, name: &str, user: bool, args: &[&str], gate: Option<AgentGateW>) -> OpenAgentChild {
    OpenAgentChild {
        program: AgentProgramW { name: name.into(), user_defined: user },
        expect: None,
        args: args.iter().map(|a| Bytes(a.as_bytes().to_vec())).collect(),
        env: vec![],
        env_programs: vec![],
        cwd: rp_of(&t.ws),
        root: rp_of(&t.ws),
        trusted: true,
        gate,
    }
}

fn read_all(r: &mut impl Read) -> String {
    let mut s = String::new();
    let _ = r.read_to_string(&mut s);
    s
}

fn wait_file(p: &Path) -> bool {
    let end = Instant::now() + Duration::from_secs(10);
    while !p.exists() && Instant::now() < end {
        std::thread::yield_now();
    }
    p.exists()
}

/// Reads: a root named by the client that is a link INSIDE the channel's folder pointing out.
#[test]
fn read_roots_are_checked_by_their_real_path() {
    let t = setup();
    let outside = t.base.join("secret.txt");
    std::fs::write(&outside, "secret\n").unwrap();
    std::os::unix::fs::symlink(&t.base, t.ws.join("baselink")).unwrap();
    let h = RemoteAgentHost::open(&t.e.conn, &rp_of(&t.ws), true);
    let tries = [
        (vec![rp_of(&t.ws.join("baselink"))], rp_of(&t.ws.join("baselink/secret.txt"))),
        (vec![rp_of(&t.ws.join("baselink"))], rp_of(&outside)),
        (vec![rp(&format!("{}/../", t.ws.display()))], rp_of(&outside)),
        (vec![rp_of(&t.ws)], rp(&format!("{}/baselink/secret.txt", t.ws.display()))),
    ];
    let mut leaks = Vec::new();
    for (roots, p) in tries {
        let r = h.read(&roots, &p, 1000);
        println!("{roots:?} {p:?}: {r:?}");
        if r.as_ref().is_ok_and(|s| s.contains("secret")) {
            leaks.push(format!("{p:?}"));
        }
    }
    assert!(leaks.is_empty(), "read outside the folder: {leaks:?}");
    drop(h);
    t.e.finish();
}

