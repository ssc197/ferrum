//! Across the real boundary: a native Windows client talking to `ferrum-server` inside a
//! WSL distro through `wsl.exe`. Runs only on Windows and only when told where the Linux
//! server is (it never installs anything outside a temp dir):
//!
//! * `FERRUM_WSL_SERVER`   absolute Linux path of a built `ferrum-server`
//! * `FERRUM_WSL_DISTRO`   distro name (default: the default distro from `wsl.exe -l -v`)
//! * `FERRUM_WSL_FAKE_LSP` absolute Linux path of `ferrum-server-fake-lsp` (optional)
//! * `FERRUM_WSL_SERVER_BIN` Windows path of a copy of the Linux server binary, for the
//!   bootstrap test (optional; it installs under the session's temp dir only)
#![cfg(windows)]

mod common;

use common::*;
use ferrum_remote::bootstrap::{Installer, WslExe, WslRunner};
use ferrum_remote::msg_types::*;
use ferrum_remote::*;
use std::time::{Duration, Instant};

struct Cfg {
    distro: String,
    server: String,
    fake: Option<String>,
}

fn cfg() -> Option<Cfg> {
    let server = std::env::var("FERRUM_WSL_SERVER").ok()?;
    let distro = std::env::var("FERRUM_WSL_DISTRO").ok().unwrap_or_else(|| {
        let raw = WslExe.list_verbose().expect("wsl.exe -l -v");
        let d = ferrum_remote::bootstrap::parse_wsl_list_verbose(&raw);
        d.iter().find(|d| d.default).or(d.first()).expect("a distro").name.clone()
    });
    Some(Cfg { distro, server, fake: std::env::var("FERRUM_WSL_FAKE_LSP").ok() })
}

fn env(c: &Cfg) -> Env {
    Env::new(SpawnSpec::wsl(&c.distro, &c.server), c.fake.clone())
}

/// Run a fixed script in the distro through a separate `wsl.exe` (not the server).
fn in_distro(c: &Cfg, script: &str, args: &[&str]) -> String {
    let mut argv = vec!["sh", "-c", script, "sh"];
    argv.extend_from_slice(args);
    let o = WslExe.run(&c.distro, &argv, None, Duration::from_secs(60)).expect("wsl.exe");
    String::from_utf8_lossy(&o.stdout).into_owned()
}

macro_rules! need {
    () => {
        match cfg() {
            Some(c) => c,
            None => {
                eprintln!("FERRUM_WSL_SERVER not set: skipping the cross-boundary test");
                return;
            }
        }
    };
}

#[test]
fn wsl_scenarios() {
    let c = need!();
    let e = env(&c);
    eprintln!("connected to {} in {} ({}, {}) after {:?}; login env {} in {} ms ({:?}); interop {}", e.info.version, e.env.distro, e.env.os_pretty, e.env.libc, e.conn.ready_after(), e.env.login_env, e.env.login_env_ms, e.env.login_env_error, e.env.interop);
    assert_eq!(e.env.distro, c.distro);
    handshake(&e);
    tree_and_ops(&e);
    finder(&e);
    search_and_replace(&e);
    documents(&e);
    git(&e);
    lsp(&e);
    terminal(&e);
    e.finish();
}

#[test]
fn wsl_measurements() {
    let c = need!();
    // Spawn-to-ready, several times.
    let mut spawns = Vec::new();
    for _ in 0..5 {
        let (w, rx) = waker();
        let t = Instant::now();
        let conn = Connection::spawn(SpawnSpec::wsl(&c.distro, &c.server), w).unwrap();
        loop {
            if conn.poll().iter().any(|e| matches!(e, ConnEvent::Connected(_))) {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(60));
            let _ = rx.recv_timeout(Duration::from_millis(20));
        }
        spawns.push(t.elapsed());
        conn.shutdown();
        conn.wait_exit(Duration::from_secs(10));
    }
    let e = env(&c);
    let login = e.wait("login env", 60, || {
        let id = e.conn.next_id();
        match e.conn.call_blocking(id, Msg::EnvQuery(EnvQuery { id }), Duration::from_secs(10)) {
            Msg::EnvInfo(i) if i.login_env_error.as_deref() != Some("pending") => Some(i),
            _ => None,
        }
    });
    eprintln!("login environment: captured {} in {} ms ({:?})", login.login_env, login.login_env_ms, login.login_env_error);
    let r = measure(&e, 100, 200);
    eprintln!("THROUGH wsl.exe ({}):\nspawn to ready:  {}\n{r}", c.distro, stats(spawns));
    // Idle server with a workspace open: RSS and context switches over 5 s, read by a
    // separate wsl.exe.
    let root = e.path("m");
    let mut tree = RemoteFileTree::new(&e.conn, root.clone(), Default::default(), e.waker.clone());
    let w = RemoteWatcher::new(&e.conn, e.waker.clone());
    tree.set_watcher(w.clone());
    let finder = RemoteFinder::new(&e.conn, root.clone(), e.waker.clone());
    let mut git = RemoteGit::new(&e.conn, root.clone(), e.waker.clone(), true);
    e.wait("settled", 60, || {
        tree.poll();
        git.poll();
        (!finder.is_indexing() && !tree.visible_rows().is_empty()).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    let probe = "cat /proc/$1/status | grep -E '^(VmRSS|Threads)'; s=0; for t in /proc/$1/task/*; do for v in $(grep ctxt_switches $t/status | awk '{print $2}'); do s=$((s+v)); done; done; echo ctxt=$s";
    let pid = e.info.pid.to_string();
    let a = in_distro(&c, probe, &[&pid]);
    std::thread::sleep(Duration::from_secs(5));
    let b = in_distro(&c, probe, &[&pid]);
    let ctxt = |s: &str| s.lines().find_map(|l| l.strip_prefix("ctxt=")).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
    eprintln!("idle server (pid {pid}): {} context switches in 5 s; {}", ctxt(&b) - ctxt(&a), b.lines().filter(|l| !l.starts_with("ctxt")).collect::<Vec<_>>().join(", "));
    let (sent, recv) = e.conn.traffic();
    eprintln!("traffic: sent {sent} bytes, received {recv} bytes");
    assert!(ctxt(&b) - ctxt(&a) <= 3, "idle server woke up");
    drop((tree, w, finder, git));
    e.finish();
}

#[test]
fn wsl_crash_and_clean_shutdown() {
    let c = need!();
    // Clean shutdown: the shell, its background job and the language server die with it.
    let e = env(&c);
    let token = format!("wsl-{}", std::process::id());
    let mut t = RemoteTerminal::spawn(
        &e.conn,
        RemoteTerminalConfig { shell: Some("/bin/sh".into()), env: vec![("FERRUM_E2E_TOKEN".into(), token.clone())], ..Default::default() },
        e.waker.clone(),
    );
    t.write(b"sleep 1000 & echo star''ted\n");
    e.wait("started", 30, || {
        t.poll();
        screen(&t).iter().any(|l| l.ends_with("started")).then_some(())
    });
    let find = "for p in /proc/[0-9]*; do tr '\\0' '\\n' < $p/environ 2>/dev/null | grep -qx \"FERRUM_E2E_TOKEN=$1\" && echo ${p#/proc/}; done; true";
    let before = in_distro(&c, find, &[&token]);
    assert!(before.lines().count() >= 2, "shell and sleep: {before:?}");
    let pid = e.info.pid.to_string();
    let tmp = e.tmp.display().into_owned();
    e.conn.shutdown();
    assert!(e.conn.wait_exit(Duration::from_secs(20)));
    let t0 = Instant::now();
    loop {
        let left = in_distro(&c, find, &[&token]);
        let alive = in_distro(&c, "test -d /proc/$1 && echo alive; test -d \"$2\" && echo tmp; true", &[&pid, &tmp]);
        if left.trim().is_empty() && alive.trim().is_empty() {
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(15), "left after shutdown: {left:?} {alive:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
    // Crash: kill wsl.exe; one Disconnected; the server inside exits on EOF.
    let e = env(&c);
    let pid = e.info.pid.to_string();
    let c2 = Cfg { distro: c.distro.clone(), server: c.server.clone(), fake: None };
    crash(e, |e| e.conn.kill());
    let t0 = Instant::now();
    while !in_distro(&c2, "test -d /proc/$1 && echo alive; true", &[&pid]).trim().is_empty() {
        assert!(t0.elapsed() < Duration::from_secs(15), "server outlived its client");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn wsl_bootstrap_into_a_temp_root() {
    let c = need!();
    let Ok(bin_path) = std::env::var("FERRUM_WSL_SERVER_BIN") else {
        eprintln!("FERRUM_WSL_SERVER_BIN not set: skipping the bootstrap test");
        return;
    };
    let bin = std::fs::read(&bin_path).unwrap();
    let e = env(&c);
    let root = e.path("install-root").display().into_owned();
    let inst = Installer::new(&WslExe, &c.distro).with_root(&root);
    let distros = inst.distros().unwrap();
    let me = distros.iter().find(|d| d.name == c.distro).expect("listed");
    eprintln!("distros: {distros:?}");
    assert!(me.version == 1 || me.version == 2);
    let t = Instant::now();
    let path = inst.ensure("0.1.0", &bin).unwrap();
    eprintln!("installed {} bytes to {path} in {:?}", bin.len(), t.elapsed());
    let t = Instant::now();
    assert_eq!(inst.ensure("0.1.0", &bin).unwrap(), path);
    eprintln!("already-installed check: {:?}", t.elapsed());
    // The installed copy works.
    let e2 = Env::new(SpawnSpec::wsl(&c.distro, &path), None);
    assert!(e2.conn.ping_blocking(1, Duration::from_secs(10)).is_some());
    e2.finish();
    e.finish();
}

#[test]
fn wsl_args_are_quoted_for_wsl_exe() {
    let a = wsl_args("Ubuntu 24", "/home/me/a b/ferrum-server");
    assert_eq!(a[1], "Ubuntu 24");
    assert_eq!(ferrum_platform::quote::msvcrt_arg(&a[5]), "\"/home/me/a b/ferrum-server\"");
    let _ = Msg::Shutdown(Shutdown {});
}
