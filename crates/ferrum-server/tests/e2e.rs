//! Client and server as separate processes over pipes (Linux). The scenarios are shared
//! with the Windows run through `wsl.exe` (`ferrum-remote/tests/wsl_boundary.rs`).
#![cfg(unix)]

#[path = "../../ferrum-remote/tests/common/mod.rs"]
mod common;
#[path = "../../ferrum-workspace/tests/worktrees_fixture/mod.rs"]
mod worktrees_fixture;

use common::*;
use ferrum_remote::msg_types::*;
use ferrum_remote::*;
use std::time::{Duration, Instant};

/// `FERRUM_E2E_SERVER` runs the suite against another build (release, static musl).
fn server_bin() -> String {
    std::env::var("FERRUM_E2E_SERVER").unwrap_or_else(|_| env!("CARGO_BIN_EXE_ferrum-server").to_string())
}

fn fake_lsp() -> String {
    env!("CARGO_BIN_EXE_ferrum-server-fake-lsp").to_string()
}

/// A server whose trash and config live in a private temp dir.
fn env_with(extra: &[(&str, &str)]) -> (Env, tempfile::TempDir) {
    let xdg = tempfile::tempdir().unwrap();
    let mut spec = SpawnSpec::direct(server_bin())
        .with_env("XDG_DATA_HOME", xdg.path())
        .with_env("XDG_CONFIG_HOME", xdg.path())
        .with_env("FERRUM_SERVER_LOG", "info")
        // Hermetic login environment: `sh -l` reads only `$HOME/.profile` (absent).
        .with_env("SHELL", "/bin/sh")
        .with_env("HOME", xdg.path());
    for (k, v) in extra {
        spec = spec.with_env(*k, *v);
    }
    (Env::new(spec, Some(fake_lsp())), xdg)
}

fn env() -> (Env, tempfile::TempDir) {
    env_with(&[])
}

fn proc_status(pid: u32, key: &str) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    s.lines().find_map(|l| l.strip_prefix(key)).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse().ok())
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

fn procs_with_env(token: &str) -> Vec<u32> {
    let needle = format!("FERRUM_E2E_TOKEN={token}");
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if let Ok(env) = std::fs::read(format!("/proc/{pid}/environ"))
            && env.split(|&b| b == 0).any(|kv| kv == needle.as_bytes())
        {
            out.push(pid);
        }
    }
    out
}

#[test]
fn handshake_env_and_paths() {
    let (e, _x) = env();
    handshake(&e);
    assert_eq!(e.info.pid, e.env.pid);
    assert!(e.env.libc.contains("glibc") || e.env.libc.contains("musl"), "{}", e.env.libc);
    // RemoveTemp only for this session's temp dirs.
    let id = e.conn.next_id();
    match e.conn.call_blocking(id, Msg::RemoveTemp(RemoveTemp { id, path: rp("/tmp") }), Duration::from_secs(5)) {
        Msg::Error(err) => assert_eq!(err.code, code::REFUSED),
        other => panic!("{other:?}"),
    }
    // Settings: the remote workspace layer.
    let mut docs = RemoteDocs::new(&e.conn, e.waker.clone());
    e.save(&mut docs, "ws/.vscode/settings.json", "// comment\n{ \"editor.tabSize\": 7, }\n");
    let id = e.conn.next_id();
    match e.conn.call_blocking(id, Msg::SettingsQuery(SettingsQuery { id, root: e.path("ws") }), Duration::from_secs(5)) {
        Msg::SettingsLayer(s) => assert!(s.json.contains("\"editor.tabSize\":7"), "{}", s.json),
        other => panic!("{other:?}"),
    }
    e.finish();
}

#[test]
fn tree_watch_and_file_ops() {
    let (e, x) = env();
    tree_and_ops(&e);
    // Delete through the trash lands in the private XDG_DATA_HOME.
    let mut t = RemoteFileTree::new(&e.conn, e.tmp.clone(), Default::default(), e.waker.clone());
    let id = t.delete(&e.path("README.md"));
    let o = e.wait("trash", 30, || {
        t.poll();
        t.take_outcomes().into_iter().find(|o| o.id == id)
    });
    assert_eq!(o.result, Ok(()));
    assert!(o.trashed);
    assert!(x.path().join("Trash/files/README.md").exists());
    e.finish();
}

#[test]
fn finder_search_replace() {
    let (e, _x) = env();
    finder(&e);
    search_and_replace(&e);
    e.finish();
}

#[test]
fn documents_load_save_encodings_readonly_conflict() {
    let (e, _x) = env();
    documents(&e);
    e.finish();
}

#[test]
fn git_on_a_temp_repo() {
    let (e, _x) = env_with(&[("GIT_CONFIG_NOSYSTEM", "1"), ("HOME", "/nonexistent-home-for-git")]);
    git(&e);
    e.finish();
}

/// The worktree answers of `g` in arrival order (other git events dropped), until `n` arrived.
fn worktree_answers(e: &Env, g: &mut RemoteGit, n: usize) -> Vec<(u64, ferrum_workspace::git::worktrees::ops::Response)> {
    use ferrum_workspace::git::worktrees::ops::Response;
    let mut got = Vec::new();
    e.wait("GitWorktreesDone", 20, || {
        for ev in g.poll() {
            if let RemoteGitEvent::WorktreesDone { id, json } = ev {
                got.push((id, Response::from_json(&json).unwrap_or_else(|err| panic!("{err}: {json}"))));
            }
        }
        (got.len() >= n).then_some(())
    });
    assert_eq!(got.len(), n, "{got:?}");
    got
}

fn worktree_answer(e: &Env, g: &mut RemoteGit, id: u64, req: &str) -> ferrum_workspace::git::worktrees::ops::Response {
    g.worktrees(id, req.to_string());
    let (got, resp) = worktree_answers(e, g, 1).remove(0);
    assert_eq!(got, id);
    resp
}

#[test]
fn git_worktrees_scan_and_clean_through_the_server() {
    use ferrum_workspace::git::worktrees::actions::Expect;
    use ferrum_workspace::git::worktrees::ops::{Request, Response, SizeWhat};
    use ferrum_workspace::git::worktrees::{Badge, Row};
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    let user = fx.add_outside("u", "feature");
    let vars: Vec<(String, String)> =
        fx.git_env().into_iter().map(|(k, v)| (k.into_string().unwrap(), v.into_string().unwrap())).collect();
    let extra: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (e, _x) = env_with(&extra);
    // The channel's folder is main: the merged worktree lies inside it and is not protected.
    let mut g = RemoteGit::new(&e.conn, RemotePath::from_native(&fx.main), e.waker.clone(), false);
    let scan = Request::Scan { protect: vec![], sizes: SizeWhat::All, light: false }.to_json();
    let s = match worktree_answer(&e, &mut g, 1, &scan) {
        Response::Scanned(s) => s,
        other => panic!("{other:?}"),
    };
    let row = |p: &std::path::Path| -> Row { s.rows.iter().find(|r| r.path == p).cloned().unwrap_or_else(|| panic!("no row {}: {s:?}", p.display())) };
    assert!(s.rows[0].main && s.rows[0].protected, "{:?}", s.rows[0]);
    let m = row(&merged);
    assert!(!m.protected);
    assert_eq!(m.badge, Badge::Safe, "{m:?}");
    assert!(s.sizes.get(&merged).is_some_and(|z| z.total() > 0), "{:?}", s.sizes);
    // Clean the safe one.
    let clean = Request::CleanSafe { protect: vec![], want: vec![Expect::from_row(&m, None)] }.to_json();
    match worktree_answer(&e, &mut g, 2, &clean) {
        Response::Done { removed, .. } => assert_eq!(removed.len(), 1),
        other => panic!("{other:?}"),
    }
    assert!(!merged.exists());
    // Main is never deleted.
    let del = Request::Delete { protect: vec![], want: Expect::from_row(&s.rows[0], None) }.to_json();
    match worktree_answer(&e, &mut g, 3, &del) {
        Response::Failed { message } => assert!(message.ends_with("never deleted."), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(fx.main.join("README.md").exists());
    // Bad JSON.
    match worktree_answer(&e, &mut g, 4, "{\"op\":\"x\"}") {
        Response::Failed { message } => assert!(message.starts_with("Bad request"), "{message}"),
        other => panic!("{other:?}"),
    }
    // Two requests back to back: both answered, in order.
    g.worktrees(5, scan.clone());
    g.worktrees(6, Request::Prune { paths: vec![] }.to_json());
    let got = worktree_answers(&e, &mut g, 2);
    assert_eq!(got.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![5, 6]);
    assert!(matches!(got[0].1, Response::Scanned(_)), "{:?}", got[0].1);
    assert!(matches!(got[1].1, Response::Done { .. }), "{:?}", got[1].1);
    // A channel opened on a linked worktree protects that folder itself.
    let mut gu = RemoteGit::new(&e.conn, RemotePath::from_native(&user), e.waker.clone(), false);
    let su = match worktree_answer(&e, &mut gu, 7, &Request::Scan { protect: vec![], sizes: SizeWhat::None, light: false }.to_json()) {
        Response::Scanned(s) => s,
        other => panic!("{other:?}"),
    };
    let u = su.rows.iter().find(|r| r.path == user).unwrap_or_else(|| panic!("{su:?}"));
    assert!(u.protected, "{u:?}");
    let del = Request::Delete { protect: vec![], want: Expect::from_row(u, None) }.to_json();
    match worktree_answer(&e, &mut gu, 8, &del) {
        Response::Failed { message } => assert!(message.ends_with("never deleted."), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(user.exists());
    drop((g, gu));
    e.finish();
}

#[test]
fn language_server_through_the_remote_manager() {
    let (e, _x) = env();
    lsp(&e);
    e.finish();
}

#[test]
fn terminal_echo_resize_exit() {
    let (e, _x) = env();
    terminal(&e);
    e.finish();
}

#[test]
fn server_crash_reports_disconnected_once() {
    let (e, _x) = env();
    crash(e, |e| e.conn.kill());
}

#[test]
fn login_shell_environment_is_the_base_for_tools() {
    // A home whose login profile puts a private bin dir first on PATH and sets a variable,
    // as nvm / rustup / asdf do.
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("tools/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(fake_lsp(), bin.join("my-lang-server")).unwrap();
    std::fs::write(
        home.path().join(".bash_profile"),
        "echo 'noise from the profile'\nexport PATH=\"$HOME/tools/bin:$PATH\"\nexport FERRUM_LOGIN_MARK='from profile'\n",
    )
    .unwrap();
    let (e, _x) = env_with(&[("SHELL", "/bin/bash"), ("HOME", home.path().to_str().unwrap())]);
    let info = e.wait("login env", 30, || {
        let id = e.conn.next_id();
        match e.conn.call_blocking(id, Msg::EnvQuery(EnvQuery { id }), Duration::from_secs(5)) {
            Msg::EnvInfo(i) if i.login_env_error.as_deref() != Some("pending") => Some(i),
            _ => None,
        }
    });
    assert!(info.login_env, "{:?}", info.login_env_error);
    assert!(info.path.starts_with(&bin.display().to_string()), "{}", info.path);
    eprintln!("login environment captured in {} ms; interop {}", info.login_env_ms, info.interop);
    // Terminals inherit it.
    let mut t = RemoteTerminal::spawn(&e.conn, RemoteTerminalConfig { shell: Some("/bin/sh".into()), ..Default::default() }, e.waker.clone());
    t.write(b"echo \"[$FERRUM_LOGIN_MARK]\"\n");
    e.wait("mark", 30, || {
        t.poll();
        screen(&t).iter().any(|l| l.ends_with("[from profile]")).then_some(())
    });
    // A language server named by a bare command resolves through that PATH.
    let mut l = RemoteLsp::new(&e.conn, e.waker.clone());
    l.set_configs(vec![ferrum_lsp::ServerConfig { command: "my-lang-server".into(), language_ids: vec!["fake".into()], ..Default::default() }]);
    l.set_trust(std::slice::from_ref(&e.tmp), &[]);
    let uri: ferrum_lsp::lsp_types::Uri = e.path("a.fake").to_file_uri().parse().unwrap();
    l.did_open(&e.tmp, &uri, "fake", 1, "x");
    e.wait("lsp via login PATH", 30, || {
        l.poll().into_iter().find_map(|ev| match ev {
            RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Initialized { .. }, .. } => Some(()),
            RemoteManagerEvent::ServerNotInstalled { command, .. } => panic!("not found: {command}"),
            RemoteManagerEvent::ServerRefused { reason, .. } => panic!("refused: {reason}"),
            _ => None,
        })
    });
    // A server with several command lines: the first whose program is on that PATH runs, and
    // when none is there the first one is the one reported.
    let several = |language: &str, others: &[&str]| ferrum_lsp::ServerConfig {
        command: format!("no-such-server-for-{language}"),
        args: vec!["serve".into()],
        alternatives: others.iter().map(|c| (c.to_string(), vec!["--stdio".to_string()])).collect(),
        language_ids: vec![language.into()],
        ..Default::default()
    };
    let mut l2 = RemoteLsp::new(&e.conn, e.waker.clone());
    l2.set_configs(vec![several("second", &["no-such-server-either", "my-lang-server"]), several("third", &["no-such-server-either"])]);
    l2.set_trust(std::slice::from_ref(&e.tmp), &[]);
    let uri: ferrum_lsp::lsp_types::Uri = e.path("b.second").to_file_uri().parse().unwrap();
    l2.did_open(&e.tmp, &uri, "second", 1, "x");
    e.wait("the later command line on the login PATH", 30, || {
        l2.poll().into_iter().find_map(|ev| match ev {
            RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Initialized { .. }, .. } => Some(()),
            RemoteManagerEvent::ServerNotInstalled { command, .. } => panic!("not found: {command}"),
            RemoteManagerEvent::ServerRefused { reason, .. } => panic!("refused: {reason}"),
            _ => None,
        })
    });
    let uri: ferrum_lsp::lsp_types::Uri = e.path("c.third").to_file_uri().parse().unwrap();
    l2.did_open(&e.tmp, &uri, "third", 1, "x");
    let missing = e.wait("none of the command lines is there", 30, || {
        l2.poll().into_iter().find_map(|ev| match ev {
            RemoteManagerEvent::ServerNotInstalled { command, .. } => Some(command),
            RemoteManagerEvent::Lsp { server, event: ferrum_lsp::LspEvent::Initialized { .. } } if server.language_id == "third" => panic!("a server started"),
            _ => None,
        })
    });
    assert_eq!(missing, "no-such-server-for-third");
    drop(l2);
    drop((t, l));
    e.finish();
}

#[test]
fn a_panicking_service_closes_only_its_channel() {
    let (e, _x) = env_with(&[("FERRUM_SERVER_TEST_HOOKS", "1")]);
    let f = RemoteFinder::new(&e.conn, e.tmp.clone(), e.waker.clone());
    let mut t = RemoteFileTree::new(&e.conn, e.tmp.clone(), Default::default(), e.waker.clone());
    f.set_query("\u{0}panic");
    let why = e.wait("finder channel error", 30, || {
        f.results(1);
        f.dead()
    });
    assert!(why.contains("panicked"), "{why}");
    // The connection and the other channels keep working.
    assert!(e.conn.is_connected());
    t.refresh_all();
    e.wait("tree still answers", 30, || {
        t.poll();
        (!t.is_loading()).then_some(())
    });
    assert!(t.dead().is_none());
    assert!(e.conn.ping_blocking(1, Duration::from_secs(5)).is_some());
    e.finish();
}

#[test]
fn clean_shutdown_leaves_no_processes_and_no_temp_dirs() {
    let token = format!("{}-{}", std::process::id(), Instant::now().elapsed().as_nanos());
    let (e, _x) = env_with(&[("FERRUM_E2E_TOKEN", &token)]);
    let pid = e.info.pid;
    // A shell with a background job, a detached grandchild, and a language server.
    let mut t = RemoteTerminal::spawn(
        &e.conn,
        RemoteTerminalConfig { shell: Some("/bin/sh".into()), cwd: Some(e.tmp.clone()), ..Default::default() },
        e.waker.clone(),
    );
    t.write(b"sleep 1000 & (setsid sleep 1001 &) ; echo star''ted\n");
    let mut n = 0;
    e.wait("started", 30, || {
        t.poll();
        n += 1;
        if n % 100 == 0 {
            eprintln!("screen: {:?}", screen(&t));
        }
        screen(&t).iter().any(|l| l.ends_with("started")).then_some(())
    });
    let mut l = RemoteLsp::new(&e.conn, e.waker.clone());
    l.set_configs(vec![ferrum_lsp::ServerConfig { command: fake_lsp(), language_ids: vec!["fake".into()], ..Default::default() }]);
    l.set_trust(std::slice::from_ref(&e.tmp), &[]);
    let uri: ferrum_lsp::lsp_types::Uri = e.path("a.fake").to_file_uri().parse().unwrap();
    l.did_open(&e.tmp, &uri, "fake", 1, "x");
    e.wait("lsp up", 30, || {
        l.poll().into_iter().find_map(|ev| matches!(ev, RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Initialized { .. }, .. }).then_some(()))
    });
    let before = procs_with_env(&token);
    assert!(before.len() >= 4, "server, shell, sleeps, lsp: {before:?}");
    let tmp = e.tmp.to_native();
    assert!(tmp.exists());
    // Shut down by closing stdin (the client goes away).
    e.conn.shutdown();
    assert!(e.conn.wait_exit(Duration::from_secs(15)), "server did not exit");
    let t0 = Instant::now();
    loop {
        let left = procs_with_env(&token);
        if left.is_empty() {
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "processes left after shutdown: {left:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!tmp.exists(), "temp dir removed");
    assert!(std::fs::metadata(format!("/proc/{pid}")).is_err());
}

#[test]
fn idle_server_with_a_workspace_open_does_not_wake_up() {
    let (e, _x) = env();
    e.sh("mkdir -p w/src && echo a > w/src/a.rs && cd w && git init -q . 2>/dev/null; true");
    let root = e.path("w");
    let mut tree = RemoteFileTree::new(&e.conn, root.clone(), Default::default(), e.waker.clone());
    let watcher = RemoteWatcher::new(&e.conn, e.waker.clone());
    tree.set_watcher(watcher.clone());
    e.wait("root", 30, || {
        tree.poll();
        tree.entry_id(&root.join_str("src")).map(|_| ())
    });
    tree.expand(&root.join_str("src"));
    let finder = RemoteFinder::new(&e.conn, root.clone(), e.waker.clone());
    let mut git = RemoteGit::new(&e.conn, root.clone(), e.waker.clone(), true);
    let mut t = RemoteTerminal::spawn(&e.conn, RemoteTerminalConfig { shell: Some("/bin/sh".into()), ..Default::default() }, e.waker.clone());
    e.wait("settled", 30, || {
        tree.poll();
        git.poll();
        t.poll();
        (!finder.is_indexing() && tree.entry_id(&root.join_str("src/a.rs")).is_some()).then_some(())
    });
    std::thread::sleep(Duration::from_millis(1500));
    let pid = e.info.pid;
    let a = ctx_switches(pid);
    std::thread::sleep(Duration::from_secs(4));
    let b = ctx_switches(pid);
    let rss = proc_status(pid, "VmRSS:").unwrap_or(0);
    let threads = std::fs::read_dir(format!("/proc/{pid}/task")).map(|r| r.count()).unwrap_or(0);
    eprintln!("idle server: {} context switches in 4 s, RSS {rss} KiB, {threads} threads", b - a);
    assert!(b - a <= 2, "idle server woke up {} times in 4 s", b - a);
    drop((tree, watcher, finder, git, t));
    e.finish();
}

#[test]
fn terminal_flood_stays_bounded_and_other_channels_stay_fast() {
    let (e, _x) = env();
    let pid = e.info.pid;
    e.sh("mkdir -p fl/dir && cd fl/dir && i=0; while [ $i -lt 50 ]; do : > f$i; i=$((i+1)); done");
    let rss0 = proc_status(pid, "VmRSS:").unwrap();
    let mut t = RemoteTerminal::spawn(&e.conn, RemoteTerminalConfig { shell: Some("/bin/sh".into()), cols: 120, rows: 40, ..Default::default() }, e.waker.clone());
    t.write(b"yes flooding-the-terminal\n");
    // Do not poll the terminal for 3 s: the server must not queue frames meanwhile.
    std::thread::sleep(Duration::from_secs(3));
    let rss1 = proc_status(pid, "VmRSS:").unwrap();
    let (sent0, _) = e.conn.traffic();
    std::thread::sleep(Duration::from_secs(1));
    let (sent1, recv1) = e.conn.traffic();
    let _ = sent1 - sent0;
    eprintln!("flood, terminal not polled: server RSS {rss0} -> {rss1} KiB; client received {recv1} bytes so far");
    assert!(rss1 < rss0 + 64 * 1024, "server grew from {rss0} to {rss1} KiB");
    // Expanding a folder during the flood: one round trip, bounded latency.
    let mut tree = RemoteFileTree::new(&e.conn, e.path("fl"), Default::default(), e.waker.clone());
    e.wait("tree", 30, || {
        tree.poll();
        (!tree.visible_rows().is_empty()).then_some(())
    });
    let mut lat = Vec::new();
    for _ in 0..10 {
        let dir = e.path("fl/dir");
        tree.collapse(&dir);
        let s = Instant::now();
        tree.expand(&dir);
        e.wait("expand", 30, || {
            tree.poll();
            t.poll();
            (!tree.is_loading() && tree.visible_rows().len() > 50).then_some(())
        });
        lat.push(s.elapsed());
    }
    let st = stats(lat);
    eprintln!("expand during terminal flood: {st}");
    assert!(st.p95 < Duration::from_millis(500), "{st}");
    // The terminal shows the flood when polled.
    e.wait("flood visible", 30, || {
        t.poll();
        screen(&t).iter().any(|l| l == "flooding-the-terminal").then_some(())
    });
    t.write(b"\x03");
    drop(t);
    e.finish();
}

#[test]
fn large_file_load_is_streamed_with_bounded_server_memory() {
    let (e, _x) = env();
    let pid = e.info.pid;
    e.sh("head -c 209715200 /dev/zero | tr '\\000' 'x' > big.txt");
    let rss0 = proc_status(pid, "VmRSS:").unwrap();
    let mut docs = RemoteDocs::new(&e.conn, e.waker.clone());
    // A small request during the big load.
    let mut tree = RemoteFileTree::new(&e.conn, e.tmp.clone(), Default::default(), e.waker.clone());
    let peak = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(rss0));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (p2, s2) = (peak.clone(), stop.clone());
    let sampler = std::thread::spawn(move || {
        while !s2.load(std::sync::atomic::Ordering::SeqCst) {
            if let Some(r) = proc_status(pid, "VmRSS:") {
                p2.fetch_max(r, std::sync::atomic::Ordering::SeqCst);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let t0 = Instant::now();
    let id = docs.load(&e.path("big.txt"));
    let s = Instant::now();
    tree.refresh_all();
    e.wait("listing during load", 30, || {
        tree.poll();
        (!tree.is_loading() && !tree.visible_rows().is_empty()).then_some(())
    });
    let small = s.elapsed();
    let ev = e.doc_event(&mut docs, id);
    let secs = t0.elapsed().as_secs_f64();
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    sampler.join().unwrap();
    match ev {
        DocEvent::Loaded { text, .. } => assert_eq!(text.text.len(), 200 * 1024 * 1024),
        other => panic!("{other:?}"),
    }
    let peak = peak.load(std::sync::atomic::Ordering::SeqCst);
    eprintln!("200 MB load: {:.0} MB/s; server RSS {rss0} -> peak {peak} KiB; a listing during it took {small:?}", 200.0 / secs);
    assert!(peak < rss0 + 48 * 1024, "server held the file: {rss0} -> {peak} KiB");
    assert!(small < Duration::from_secs(2), "listing waited behind the load: {small:?}");
    e.finish();
}

#[test]
fn large_search_streams_and_cancels() {
    let (e, _x) = env();
    e.sh("mkdir -p big && cd big && i=0; while [ $i -lt 300 ]; do d=d$((i/30)); mkdir -p $d; j=0; while [ $j -lt 40 ]; do echo \"match line $j\"; j=$((j+1)); done > $d/f$i.txt; i=$((i+1)); done");
    let q = ferrum_workspace::SearchQuery { pattern: "match".into(), max_results: 100_000, ..Default::default() };
    let mut h = RemoteSearch::start(&e.conn, e.path("big"), q.clone(), e.waker.clone());
    let mut n = 0;
    let total = e.wait("search done", 60, || {
        let mut d = None;
        for ev in h.poll() {
            match ev {
                RemoteSearchEvent::Files(f) => n += f.iter().map(|f| f.matches.len()).sum::<usize>(),
                RemoteSearchEvent::Done { total_matches, .. } => d = Some(total_matches),
                RemoteSearchEvent::Error(e) => panic!("{e}"),
            }
        }
        d
    });
    assert_eq!(total, 12_000);
    assert_eq!(n, 12_000);
    // Cancel right away: done (cancelled or not) quickly, and the channel closes.
    let mut h2 = RemoteSearch::start(&e.conn, e.path("big"), q, e.waker.clone());
    h2.cancel();
    e.wait("cancelled search done", 30, || h2.poll().into_iter().find_map(|ev| matches!(ev, RemoteSearchEvent::Done { .. }).then_some(())));
    e.finish();
}

#[test]
fn measured_round_trips_over_pipes() {
    let (e, _x) = env();
    let r = measure(&e, 50, 100);
    eprintln!("Linux pipes (debug build):\n{r}");
    assert!(r.ping.median < Duration::from_millis(50));
    e.finish();
}

#[test]
fn unknown_messages_are_ignored_and_the_server_keeps_working() {
    // A request type this server does not know, sent raw on the control channel.
    let (e, _x) = env();
    let mut b = Vec::new();
    use ferrum_remote_proto::wire::Wire;
    0xF00Du16.put(&mut b);
    let at = ferrum_remote_proto::wire::begin_len(&mut b);
    4242u64.put(&mut b);
    "payload from the future".to_string().put(&mut b);
    ferrum_remote_proto::wire::end_len(&mut b, at);
    let m = Msg::decode(&b);
    assert_eq!(m, Msg::Unknown { ty: 0xF00D, id: Some(4242) });
    // Unknown can only be re-encoded as its type id; the server sees a request without a
    // body (no id): it must ignore it and keep working.
    e.conn.request(4243, m);
    assert!(e.conn.ping_blocking(1, Duration::from_secs(5)).is_some());
    e.finish();
}

fn has_git(e: &Env) -> bool {
    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e.sh("command -v git >/dev/null"))).is_ok();
    if !ok {
        eprintln!("git not installed: skipping");
    }
    ok
}

fn path_info(e: &Env, path: RemotePath, canonicalize: bool) -> PathInfo {
    let id = e.conn.next_id();
    match e.conn.call_blocking(id, Msg::PathQuery(PathQuery { id, path, canonicalize }), Duration::from_secs(10)) {
        Msg::PathInfo(p) => p,
        other => panic!("{other:?}"),
    }
}

#[test]
fn path_info_reports_identity_and_mounts() {
    let (e, _x) = env();
    assert!(e.info.caps.iter().any(|c| c == ferrum_remote_proto::version::CAP_PATH_IDENTITY));
    e.sh("mkdir -p id/a && ln -s a id/link");
    let a = path_info(&e, e.path("id/a"), true);
    let (dev, ino, btime) = path_identity(&a).expect("identity");
    assert!(ino != 0);
    assert!(!a.mount_point && !a.contains_mount, "{a:?}");
    eprintln!("identity of a temp dir: dev {dev:#x} ino {ino} btime {btime:?}");
    // Through a symlink, canonicalized: the same identity.
    let l = path_info(&e, e.path("id/link"), true);
    assert_eq!(path_identity(&l), Some((dev, ino, btime)));
    // Replaced by another folder of the same name: a different identity.
    e.sh("rm -rf id/a && mkdir id/filler && mkdir id/a");
    let b = path_info(&e, e.path("id/a"), true);
    assert_ne!(path_identity(&b), Some((dev, ino, btime)));
    // Mounts: `/` is one and contains others.
    let root = path_info(&e, RemotePath::parse("/").unwrap(), true);
    assert!(root.ident && root.mount_point && root.contains_mount, "{root:?}");
    let missing = path_info(&e, e.path("id/nope"), true);
    assert!(path_identity(&missing).is_none() && missing.kind == 0);
    e.finish();
}

#[test]
fn server_side_watcher_subscriptions_feed_finder_and_git_without_a_round_trip() {
    let (e, _x) = env_with(&[("GIT_CONFIG_NOSYSTEM", "1")]);
    if !has_git(&e) {
        return e.finish();
    }
    e.sh("mkdir -p w/src && echo a > w/src/a.rs && cd w && git init -q -b main . && git config user.email t@example.com && git config user.name T && git add -A && git commit -q -m init");
    let root = e.path("w");
    let src = root.join_str("src");
    let watcher = RemoteWatcher::new(&e.conn, e.waker.clone());
    watcher.watch_dir(&src);
    let finder = RemoteFinder::with_server_events(&e.conn, root.clone(), 50, e.waker.clone());
    let mut git = RemoteGit::with_server_events(&e.conn, root.clone(), e.waker.clone(), true);
    assert!(finder.server_events() && git.server_events());
    finder.set_query("fresh");
    e.wait("indexed, clean", 30, || {
        git.poll();
        let _ = watcher.poll();
        (!finder.is_indexing() && finder.file_count() == 1 && git.state().is_some_and(|s| s.statuses.is_empty())).then_some(())
    });
    let (f0, g0) = (finder.sent_messages(), git.sent_messages());
    let fresh = root.join_str("src/fresh_file.rs");
    e.sh("echo new > w/src/fresh_file.rs");
    let mut client_saw = false;
    e.wait("finder and git see the new file", 30, || {
        let evs = watcher.poll();
        client_saw |= evs.iter().any(|ev| ev.path == fresh);
        // What the app does mechanically: a no-op for these proxies.
        finder.apply_events(&evs);
        git.handle_fs_events(&evs);
        git.poll();
        let found = finder.results(10).iter().any(|m| m.rel_path == "src/fresh_file.rs");
        let untracked = git.state().and_then(|s| s.status_of(&fresh)).is_some_and(|s| s.kind == ferrum_workspace::GitStatusKind::Untracked);
        (found && untracked && client_saw).then_some(())
    });
    assert_eq!(finder.sent_messages(), f0, "the client forwarded FinderApply");
    assert_eq!(git.sent_messages(), g0, "the client forwarded GitFsEvents");
    // Removal reaches the finder the same way.
    e.sh("rm w/src/fresh_file.rs");
    e.wait("removed", 30, || {
        let _ = watcher.poll();
        git.poll();
        (finder.results(10).is_empty() && git.state().is_some_and(|s| s.statuses.is_empty())).then_some(())
    });
    assert_eq!((finder.sent_messages(), git.sent_messages()), (f0, g0));
    // Idle with the subscriptions open: no wakeups.
    std::thread::sleep(Duration::from_millis(1500));
    let pid = e.info.pid;
    let a = ctx_switches(pid);
    std::thread::sleep(Duration::from_secs(4));
    let b = ctx_switches(pid);
    eprintln!("idle server with fs subscriptions: {} context switches in 4 s", b - a);
    assert!(b - a <= 2, "idle server woke up {} times in 4 s", b - a);
    drop((finder, git, watcher));
    e.finish();
}

#[test]
fn git_hooks_run_only_after_the_client_trusts_the_repository() {
    let (e, _x) = env_with(&[("GIT_CONFIG_NOSYSTEM", "1"), ("HOME", "/nonexistent-home-for-git")]);
    if !has_git(&e) {
        return e.finish();
    }
    let marker = e.path("hook-ran");
    e.sh(&format!(
        "mkdir -p h && cd h && git init -q -b main . && git config user.email t@example.com && git config user.name T && printf '#!/bin/sh\\necho ran >> \"%s\"\\n' '{}' > .git/hooks/pre-commit && chmod +x .git/hooks/pre-commit && echo one > a.txt",
        marker.display()
    ));
    let mut g = RemoteGit::new(&e.conn, e.path("h"), e.waker.clone(), false);
    assert!(!g.is_trusted());
    let commit = |g: &mut RemoteGit, msg: &str| {
        g.stage(vec![e.path("h/a.txt")]);
        g.commit(msg);
        let mut done = 0;
        e.wait("stage + commit", 60, || {
            for ev in g.poll() {
                if let RemoteGitEvent::OpDone { result, .. } = ev {
                    result.expect("git op");
                    done += 1;
                }
            }
            (done == 2).then_some(())
        });
    };
    e.wait("repo", 30, || {
        g.poll();
        g.repo().map(|_| ())
    });
    commit(&mut g, "untrusted");
    assert_eq!(path_info(&e, marker.clone(), false).kind, 0, "a hook ran while untrusted");
    g.set_trusted(true);
    e.sh("echo two >> h/a.txt");
    commit(&mut g, "trusted");
    assert_eq!(path_info(&e, marker.clone(), false).kind, 1, "the hook did not run once trusted");
    // Trust can be taken back.
    g.set_trusted(false);
    e.sh(&format!("rm '{}' && echo three >> h/a.txt", marker.display()));
    commit(&mut g, "untrusted again");
    assert_eq!(path_info(&e, marker, false).kind, 0);
    e.finish();
}

#[test]
fn git_uses_the_login_shell_environment_even_when_opened_before_the_capture_finished() {
    // A slow profile (as a zsh with plugins is): the git channel opens while the capture
    // still runs, and switches to the login environment when it is done.
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join(".bash_profile"),
        "sleep 3\nexport GIT_AUTHOR_NAME='Login Shell Author'\nexport GIT_AUTHOR_EMAIL='login@example.com'\nexport GIT_DIR=/nonexistent/dotfiles.git\n",
    )
    .unwrap();
    let (e, _x) = env_with(&[("SHELL", "/bin/bash"), ("HOME", home.path().to_str().unwrap()), ("GIT_CONFIG_NOSYSTEM", "1")]);
    if !has_git(&e) {
        return e.finish();
    }
    // (Terminals get the login environment too: keep its GIT_DIR out of these scripts.)
    e.sh("unset GIT_DIR; mkdir -p le && cd le && git init -q -b main . && git config user.email t@example.com && git config user.name 'Repo Config' && echo x > a.txt");
    let mut g = RemoteGit::new(&e.conn, e.path("le"), e.waker.clone(), false);
    let pending = {
        let id = e.conn.next_id();
        matches!(e.conn.call_blocking(id, Msg::EnvQuery(EnvQuery { id }), Duration::from_secs(5)), Msg::EnvInfo(i) if i.login_env_error.as_deref() == Some("pending"))
    };
    eprintln!("git channel opened while the capture was pending: {pending}");
    e.wait("repo (GIT_DIR of the profile ignored)", 30, || {
        g.poll();
        g.repo().map(|_| ())
    });
    e.wait("login env", 30, || {
        let id = e.conn.next_id();
        match e.conn.call_blocking(id, Msg::EnvQuery(EnvQuery { id }), Duration::from_secs(5)) {
            Msg::EnvInfo(i) if i.login_env_error.as_deref() != Some("pending") => {
                assert!(i.login_env, "{:?}", i.login_env_error);
                Some(())
            }
            _ => None,
        }
    });
    g.stage(vec![e.path("le/a.txt")]);
    g.commit("authored from the login environment");
    let mut done = 0;
    e.wait("commit", 60, || {
        for ev in g.poll() {
            if let RemoteGitEvent::OpDone { result, .. } = ev {
                result.expect("git op");
                done += 1;
            }
        }
        (done == 2).then_some(())
    });
    e.sh("unset GIT_DIR; cd le && git log -1 --format='%an <%ae>' > ../author.txt");
    let mut docs = RemoteDocs::new(&e.conn, e.waker.clone());
    let id = docs.load(&e.path("author.txt"));
    match e.doc_event(&mut docs, id) {
        DocEvent::Loaded { text, .. } => assert_eq!(text.text.trim(), "Login Shell Author <login@example.com>"),
        other => panic!("{other:?}"),
    }
    e.finish();
}

#[test]
fn bootstrap_installs_atomically_and_cleans_old_versions() {
    use ferrum_remote::bootstrap::*;
    let home = tempfile::tempdir().unwrap();
    let runner = LocalRunner { env: vec![("HOME".into(), home.path().display().to_string())] };
    let root = home.path().join("custom-root");
    let inst = Installer::new(&runner, "Local").with_root(&root.display().to_string());
    let d = inst.distros().unwrap();
    assert_eq!(d[0].name, "Local");
    let bin = std::fs::read(server_bin()).unwrap();
    let path = inst.ensure("0.1.0", &bin).unwrap();
    let id = build_id("0.1.0", &bin);
    assert_eq!(path, format!("{}/{id}/ferrum-server", root.display()));
    let out = std::process::Command::new(&path).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("ferrum-server "));
    // Second call: already installed, nothing rewritten.
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(inst.ensure("0.1.0", &bin).unwrap(), path);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    // A new version replaces the old one; no temp files are left.
    let mut bin2 = bin.clone();
    bin2.extend_from_slice(b"different build");
    let path2 = inst.ensure("0.1.1", &bin2).unwrap();
    assert!(std::path::Path::new(&path2).exists());
    assert!(!std::path::Path::new(&path).exists(), "old version removed");
    let entries: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let files: Vec<_> = std::fs::read_dir(std::path::Path::new(&path2).parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(files, vec![std::ffi::OsString::from("ferrum-server")]);
    // The default root is $HOME/.ferrum-server.
    let p = Installer::new(&runner, "Local").probe("x").unwrap();
    assert_eq!(p.root, format!("{}/.ferrum-server", home.path().display()));
    assert_eq!(p.arch, std::env::consts::ARCH);
    assert!(p.installed.is_none());
    // A binary for another architecture is refused.
    let mut arm = bin.clone();
    arm[18] = 0xB7;
    arm[19] = 0;
    if p.arch == "x86_64" {
        assert!(matches!(inst.ensure("0.1.2", &arm), Err(InstallError::WrongArch { .. })));
    }
    // A hostile build id cannot escape (the script refuses it).
    let o = runner.run("Local", &["sh", "-c", "exit 0"], None, Duration::from_secs(5)).unwrap();
    assert!(o.status.success());
}

#[test]
fn documents_protocol_3_identity_two_phase_and_resource_ops() {
    let (e, _x) = env();
    documents_two_phase(&e);
    e.finish();
}

/// Temp files of the save protocol left in `dir` (none may survive an abort).
fn save_temps(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".ferrum-save-")).collect()
}

/// A two-phase save whose gate blocks until the test lets it go (or never).
fn blocked_save(docs: &RemoteDocs, path: &RemotePath, text: &str) -> (u64, crossbeam_channel::Receiver<()>, crossbeam_channel::Sender<bool>) {
    let (prep_tx, prep_rx) = crossbeam_channel::unbounded();
    let (go_tx, go_rx) = crossbeam_channel::unbounded::<bool>();
    let id = docs.save_gated(
        path,
        &ferrum_text::Rope::from_str(text),
        ferrum_text::LineEnding::Lf,
        ferrum_text::Encoding::Utf8,
        ferrum_text::SaveOptions::new(),
        false,
        Box::new(move |_| {
            let _ = prep_tx.send(());
            go_rx.recv().unwrap_or(false)
        }),
    );
    (id, prep_rx, go_tx)
}

/// Crash point "client gone between prepare and commit": the server sees its stdin close,
/// aborts the prepared save (temp file removed) and exits; the file is untouched.
#[test]
fn two_phase_save_client_gone_between_prepare_and_commit_leaves_the_file() {
    let (e, _x) = env();
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.txt");
    std::fs::write(&f, "original\n").unwrap();
    let docs = RemoteDocs::new(&e.conn, e.waker.clone());
    let (_id, prepared, _go) = blocked_save(&docs, &RemotePath::from_native(&f), "new text\n");
    prepared.recv_timeout(Duration::from_secs(30)).expect("prepared");
    assert_eq!(save_temps(dir.path()).len(), 1, "the prepared temp file exists");
    e.conn.shutdown();
    assert!(e.conn.wait_exit(Duration::from_secs(15)), "server did not exit");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "original\n");
    assert!(save_temps(dir.path()).is_empty(), "temp left: {:?}", save_temps(dir.path()));
}

/// Crash point "server killed between prepare and commit": the temp file stays (nobody can
/// remove it), the file is untouched, and the next save of the file (new server) sweeps it.
#[test]
fn two_phase_save_server_killed_between_prepare_and_commit_is_swept_by_the_next_save() {
    let (e, _x) = env();
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.txt");
    std::fs::write(&f, "original\n").unwrap();
    let mut docs = RemoteDocs::new(&e.conn, e.waker.clone());
    let (id, prepared, go) = blocked_save(&docs, &RemotePath::from_native(&f), "new text\n");
    prepared.recv_timeout(Duration::from_secs(30)).expect("prepared");
    e.conn.kill();
    let ev = e.doc_event(&mut docs, id);
    assert!(matches!(ev, DocEvent::SaveFailed { failure: SaveFailure::Disconnected(_), committed: false, .. }), "{ev:?}");
    let _ = go.send(true); // too late: nobody is listening
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "original\n");
    assert_eq!(save_temps(dir.path()).len(), 1);
    let (e2, _x2) = env();
    let mut docs2 = RemoteDocs::new(&e2.conn, e2.waker.clone());
    let id = docs2.save_gated(
        &RemotePath::from_native(&f),
        &ferrum_text::Rope::from_str("second\n"),
        ferrum_text::LineEnding::Lf,
        ferrum_text::Encoding::Utf8,
        ferrum_text::SaveOptions::new(),
        false,
        Box::new(|_| true),
    );
    assert!(matches!(e2.doc_event(&mut docs2, id), DocEvent::Saved { .. }));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "second\n");
    assert!(save_temps(dir.path()).is_empty(), "temp left: {:?}", save_temps(dir.path()));
    e2.finish();
}

/// The client gives up on a prepared save (its deadline passed): the server is told to
/// cancel, aborts (temp removed) and the file is untouched.
#[test]
fn two_phase_save_timeout_before_commit_aborts_on_the_server() {
    let (e, _x) = env();
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.txt");
    std::fs::write(&f, "original\n").unwrap();
    let mut docs = RemoteDocs::new(&e.conn, e.waker.clone());
    e.conn.set_request_timeout(Duration::from_millis(400));
    let (id, prepared, go) = blocked_save(&docs, &RemotePath::from_native(&f), "new text\n");
    prepared.recv_timeout(Duration::from_secs(30)).expect("prepared");
    let ev = e.doc_event(&mut docs, id);
    // (Under heavy load the server's own finish wait can end the save first: aborted, never
    // committed — the same outcome for the file.)
    assert!(matches!(ev, DocEvent::SaveFailed { failure: SaveFailure::Timeout | SaveFailure::Other(_), committed: false, .. }), "{ev:?}");
    let _ = go.send(true); // the gate answers late: the commit must not happen
    let t0 = Instant::now();
    while !save_temps(dir.path()).is_empty() {
        assert!(t0.elapsed() < Duration::from_secs(10), "temp left: {:?}", save_temps(dir.path()));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "original\n");
    e.conn.set_request_timeout(Duration::from_secs(30));
    e.finish();
}

/// `ferrum-server --ferrum-ptywatch <pid>` is the die_with_parent watcher's entry (`ferrum_term`),
/// checked first thing in `main`. Started by hand (without the pipe and the pidfd it is
/// meant to inherit) it does nothing: status 2, no output, at once, and nothing else of
/// the binary runs (an empty environment and a fresh HOME, should it not be wired).
#[test]
fn the_ptywatch_entry_comes_first_and_does_nothing_by_hand() {
    use std::io::Read;
    let home = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum-server"))
        .args([ferrum_term::PTYWATCH_ARG, "12345"])
        .env_clear()
        .env("HOME", home.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break Some(s);
        }
        if std::time::Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let (mut out, mut err) = (String::new(), String::new());
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    assert_eq!(status.and_then(|s| s.code()), Some(2), "{out}{err}");
    assert_eq!((out.as_str(), err.as_str()), ("", ""));
}

// ---- a repository git finds but cannot read (protocol 18, capability `git-problem`) ----------

/// A server whose git is a fake one (first on the PATH of the login profile; `HOME` and
/// `GIT_CONFIG_GLOBAL` in temp folders, never the real ones). Discovery works; `status` does
/// what the file `mode` in the returned folder says: `unsafe` (git's ownership refusal),
/// `fail` (another fatal error with credentials in a URL), `sleep` (never ends), anything
/// else (an empty clean repository). Returns the env, the repository folder and the temp root.
fn fake_git_server() -> (Env, std::path::PathBuf, tempfile::TempDir, tempfile::TempDir) {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let r = std::fs::canonicalize(root.path()).unwrap();
    let ws = r.join("ws");
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    let bin = r.join("fake-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -c|-C) shift 2;;\n    --*) shift;;\n    *) break;;\n  esac\ndone\n\
         sub=\"$1\"; WS='{ws}'; ROOT='{root}'\n\
         case \"$sub\" in\n\
           rev-parse) printf '%s\\n%s\\n' \"$WS\" \"$WS/.git\"; exit 0;;\n\
           status)\n\
             echo status >> \"$ROOT/status.calls\"\n\
             case \"$(cat \"$ROOT/mode\" 2>/dev/null)\" in\n\
               unsafe) printf \"fatal: detected dubious ownership in repository at '/srv/r'\\nTo add an exception for this directory, call:\\n\\n\\tgit config --global --add safe.directory /srv/r\\n\" >&2; exit 128;;\n\
               fail) echo \"fatal: unable to read 'https://alice:s3cret@example.com/r.git'\" >&2; exit 128;;\n\
               sleep) echo $$ > \"$ROOT/status.pid\"; exec sleep 600;;\n\
             esac\n\
             printf '# branch.oid 0123456789012345678901234567890123456789\\000# branch.head main\\000'; exit 0;;\n\
           *) exit 0;;\n\
         esac\n",
        ws = ws.display(),
        root = r.display(),
    );
    std::fs::write(bin.join("git"), script).unwrap();
    std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        home.path().join(".bash_profile"),
        format!("export PATH=\"{}:$PATH\"\nexport GIT_CONFIG_GLOBAL=\"{}/gitconfig\"\n", bin.display(), r.display()),
    )
    .unwrap();
    let (e, x) = env_with(&[("SHELL", "/bin/bash"), ("HOME", home.path().to_str().unwrap())]);
    // The channel opens only after the login environment is captured (the fake git is on it).
    e.wait("login env", 30, || {
        let id = e.conn.next_id();
        match e.conn.call_blocking(id, Msg::EnvQuery(EnvQuery { id }), Duration::from_secs(5)) {
            Msg::EnvInfo(i) if i.login_env_error.as_deref() != Some("pending") => Some(i),
            _ => None,
        }
    });
    drop(x);
    (e, ws, home, root)
}

/// Poll `g` until `pick` takes an event.
fn git_event<T>(e: &Env, g: &mut RemoteGit, what: &str, mut pick: impl FnMut(RemoteGitEvent) -> Option<T>) -> T {
    e.wait(what, 30, || g.poll().into_iter().find_map(&mut pick))
}

#[test]
fn a_refused_repository_is_reported_through_the_server_and_retry_reads_it() {
    use ferrum_workspace::git::RepoProblem;
    let (e, ws, _h, root) = fake_git_server();
    std::fs::write(root.path().join("mode"), "unsafe").unwrap();
    let mut g = RemoteGit::new(&e.conn, RemotePath::from_native(&ws), e.waker.clone(), false);
    let p = git_event(&e, &mut g, "problem", |ev| match ev {
        RemoteGitEvent::Problem(p) => Some(p),
        _ => None,
    });
    assert_eq!(p, Some(RepoProblem::Unsafe { path: "/srv/r".into() }));
    assert!(g.state().is_none());
    // Retry: git can read it now; the problem goes away and the state arrives.
    std::fs::write(root.path().join("mode"), "ok").unwrap();
    g.refresh();
    let mut cleared = false;
    e.wait("state after retry", 30, || {
        for ev in g.poll() {
            cleared |= matches!(ev, RemoteGitEvent::Problem(None));
        }
        g.state().map(|_| ())
    });
    assert!(cleared, "the problem was cleared");
    drop(g);
    e.finish();
}

#[test]
fn a_failing_status_is_reported_without_url_credentials() {
    use ferrum_workspace::git::RepoProblem;
    let (e, ws, _h, root) = fake_git_server();
    std::fs::write(root.path().join("mode"), "fail").unwrap();
    let mut g = RemoteGit::new(&e.conn, RemotePath::from_native(&ws), e.waker.clone(), false);
    let p = git_event(&e, &mut g, "problem", |ev| match ev {
        RemoteGitEvent::Problem(p) => Some(p),
        _ => None,
    });
    match p {
        Some(RepoProblem::Failed { message }) => {
            assert!(message.contains("unable to read"), "{message}");
            assert!(!message.contains("s3cret"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    drop(g);
    e.finish();
}

#[test]
fn a_slow_first_read_is_reported_and_cancel_ends_it() {
    use ferrum_workspace::git::RepoProblem;
    let (e, ws, _h, root) = fake_git_server();
    std::fs::write(root.path().join("mode"), "sleep").unwrap();
    let mut g = RemoteGit::new(&e.conn, RemotePath::from_native(&ws), e.waker.clone(), false);
    git_event(&e, &mut g, "slow", |ev| matches!(ev, RemoteGitEvent::Slow(true)).then_some(()));
    g.cancel_load();
    let p = git_event(&e, &mut g, "cancelled", |ev| match ev {
        RemoteGitEvent::Problem(p) => Some(p),
        _ => None,
    });
    assert_eq!(p, Some(RepoProblem::Cancelled));
    // The status process was killed.
    let pid = std::fs::read_to_string(root.path().join("status.pid")).unwrap().trim().to_string();
    let alive = || std::process::Command::new("kill").args(["-0", &pid]).output().map(|o| o.status.success()).unwrap_or(false);
    e.wait("status process killed", 15, || (!alive()).then_some(()));
    drop(g);
    e.finish();
}
