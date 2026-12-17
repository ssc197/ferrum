mod common;

use std::time::{Duration, Instant};

use common::*;
use crossbeam_channel::Receiver;
use ferrum_lsp::manager::ServerStatus;
use ferrum_lsp::{LspEvent, LspManager, ManagerEvent, ManagerOptions, ServerConfig};
use serde_json::{json, Value};

struct Mt {
    m: LspManager,
    rx: Receiver<()>,
    buf: Vec<ManagerEvent>,
}

impl Mt {
    fn new(cfgs: Vec<ServerConfig>, opts: ManagerOptions) -> Mt {
        let (w, rx) = waker();
        Mt { m: LspManager::with_options(cfgs, w, opts), rx, buf: vec![] }
    }

    fn wait<T>(&mut self, mut f: impl FnMut(&ManagerEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.buf.extend(self.m.poll());
            if let Some(i) = self.buf.iter().position(|e| f(e).is_some()) {
                let e = self.buf.remove(i);
                return f(&e).unwrap();
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "timeout; buffered: {:?}", self.buf);
            let _ = self.rx.recv_timeout(rem);
        }
    }

    fn drain_now(&mut self) {
        self.buf.extend(self.m.poll());
    }
}

fn fast() -> ManagerOptions {
    ManagerOptions {
        max_restarts: 3,
        backoff_base: Duration::from_millis(20),
        backoff_max: Duration::from_millis(200),
        shutdown_timeout: Duration::from_secs(10),
    }
}

#[test]
fn lazy_start_and_sharing() {
    let mut mt = Mt::new(vec![fake_config(&[])], fast());
    assert_eq!(mt.m.servers().count(), 0);
    let a = uri("/tmp/a.fake");
    let b = uri("/tmp/b.fake");
    // unknown language: no server
    assert!(mt.m.did_open(&root(), &a, "unknown", 1, "").is_none());
    assert_eq!(mt.m.servers().count(), 0);
    let k1 = mt.m.did_open(&root(), &a, "fake", 1, "one").unwrap();
    let k2 = mt.m.did_open(&root(), &b, "fake", 1, "two").unwrap();
    assert_eq!(k1, k2);
    assert_eq!(mt.m.servers().count(), 1);
    // a different root gets its own server
    let other_root = std::env::temp_dir();
    let k3 = mt.m.did_open(&other_root, &uri("/tmp/c.fake"), "fake", 1, "").unwrap();
    assert_ne!(k1, k3);
    assert_eq!(mt.m.servers().count(), 2);
    mt.wait(|e| matches!(e, ManagerEvent::ServerStarted { restart: false, .. }).then_some(()));
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    assert_eq!(mt.m.server_for_uri(&a), Some(&k1));
    let c = mt.m.client(&k1).unwrap();
    let id = c.request_raw("fake/received", Value::Null);
    let r = mt.wait(|e| match e {
        ManagerEvent::Lsp { event: LspEvent::Response { id: i, result, .. }, .. } if *i == id => Some(result.clone()),
        _ => None,
    });
    let methods: Vec<_> = r.unwrap().as_array().unwrap().iter().map(|m| m["method"].as_str().unwrap_or("").to_string()).collect();
    assert_eq!(methods.iter().filter(|m| *m == "textDocument/didOpen").count(), 2);
    mt.m.did_close(&a);
    assert!(mt.m.server_for_uri(&a).is_none());
}

#[test]
fn missing_binary_reported_once_without_retry_storm() {
    let cfg = ServerConfig {
        command: "no-such-language-server-binary".into(),
        language_ids: vec!["fake".into()],
        ..Default::default()
    };
    let mut mt = Mt::new(vec![cfg], fast());
    let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
    let cmd = mt.wait(|e| match e {
        ManagerEvent::ServerNotInstalled { command, .. } => Some(command.clone()),
        _ => None,
    });
    assert_eq!(cmd, "no-such-language-server-binary");
    assert_eq!(mt.m.status(&key), Some(ServerStatus::NotInstalled));
    for i in 0..5 {
        mt.m.did_open(&root(), &uri(&format!("/tmp/{i}.fake")), "fake", 1, "");
    }
    std::thread::sleep(Duration::from_millis(100)); // negative check: let any retry surface
    mt.drain_now();
    assert!(mt.buf.is_empty(), "unexpected events: {:?}", mt.buf);
    // edits are ignored quietly
    mt.m.did_change(&uri("/tmp/a.fake"), 2, vec![], String::new);
}

#[test]
fn crash_restarts_with_backoff_and_reopens() {
    let mut mt = Mt::new(vec![fake_config(&[])], fast());
    let u = uri("/tmp/a.fake");
    let key = mt.m.did_open(&root(), &u, "fake", 1, "text").unwrap();
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    mt.m.client(&key).unwrap().request_raw("fake/crash", Value::Null);
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::ServerExited { expected: false, .. }, .. }).then_some(()));
    let (attempt, delay) = mt.wait(|e| match e {
        ManagerEvent::ServerRestarting { attempt, delay, .. } => Some((*attempt, *delay)),
        _ => None,
    });
    assert_eq!((attempt, delay), (1, Duration::from_millis(20)));
    let docs = mt.wait(|e| match e {
        ManagerEvent::ServerStarted { restart: true, documents, .. } => Some(documents.clone()),
        _ => None,
    });
    assert_eq!(docs, vec![u.clone()]);
    // app re-sends the document, then the server works again
    mt.m.did_open(&root(), &u, "fake", 2, "text2");
    let id = mt.m.client(&key).unwrap().request_raw("fake/echo", json!("again"));
    let r = mt.wait(|e| match e {
        ManagerEvent::Lsp { event: LspEvent::Response { id: i, result, .. }, .. } if *i == id => Some(result.clone()),
        _ => None,
    });
    assert_eq!(r.unwrap(), json!("again"));
    assert_eq!(mt.m.status(&key), Some(ServerStatus::Running));
}

#[test]
fn gives_up_after_max_restarts_with_growing_backoff() {
    let mut mt = Mt::new(vec![fake_config(&[("FAKE_LSP_ALWAYS_CRASH", "1")])], fast());
    let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
    let mut delays = vec![];
    for attempt in 1..=3 {
        let d = mt.wait(|e| match e {
            ManagerEvent::ServerRestarting { attempt: a, delay, .. } if *a == attempt => Some(*delay),
            _ => None,
        });
        delays.push(d);
    }
    assert_eq!(delays, [Duration::from_millis(20), Duration::from_millis(40), Duration::from_millis(80)]);
    mt.wait(|e| matches!(e, ManagerEvent::ServerFailed { .. }).then_some(()));
    assert_eq!(mt.m.status(&key), Some(ServerStatus::GivenUp));
    assert!(mt.m.client(&key).is_none());
    // no further restarts
    mt.buf.clear();
    std::thread::sleep(Duration::from_millis(150));
    mt.drain_now();
    assert!(!mt.buf.iter().any(|e| matches!(e, ManagerEvent::ServerStarted { .. } | ManagerEvent::ServerRestarting { .. })));
}

#[test]
fn shutdown_blocking_stops_servers_cleanly() {
    let path = std::env::temp_dir().join(format!("ferrum-lsp-mgr-exit-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut mt = Mt::new(vec![fake_config(&[("FAKE_LSP_EXIT_FILE", path.to_str().unwrap())])], fast());
    mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "");
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    mt.m.shutdown_blocking(Duration::from_secs(10)); // blocks until the server is gone
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "clean");
    assert!(mt.m.servers().all(|(k, _)| mt.m.client(k).is_none()));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn drop_shuts_servers_down_in_background() {
    let path = std::env::temp_dir().join(format!("ferrum-lsp-mgr-bg-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    {
        let mut mt = Mt::new(vec![fake_config(&[("FAKE_LSP_EXIT_FILE", path.to_str().unwrap())])], fast());
        mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "");
        mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    }
    let deadline = Instant::now() + TIMEOUT;
    while std::fs::read_to_string(&path).unwrap_or_default().is_empty() {
        assert!(Instant::now() < deadline, "server never shut down");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "clean");
    let _ = std::fs::remove_file(&path);
}

/// A server that never answers: dropping the manager must not wait for it,
/// yet the process must still be killed (and reaped) afterwards.
#[cfg(target_os = "linux")]
#[test]
fn drop_does_not_block_on_unresponsive_server_but_still_kills_it() {
    let pidfile = std::env::temp_dir().join(format!("ferrum-lsp-mgr-hang-{}", std::process::id()));
    let _ = std::fs::remove_file(&pidfile);
    let cfg = ServerConfig {
        command: "sh".into(),
        args: vec!["-c".into(), format!("echo $$ > {}; exec sleep 60", pidfile.display())],
        language_ids: vec!["fake".into()],
        ..Default::default()
    };
    let opts = ManagerOptions { shutdown_timeout: Duration::from_millis(300), ..fast() };
    let mut mt = Mt::new(vec![cfg], opts);
    mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "");
    let deadline = Instant::now() + TIMEOUT;
    let pid: u32 = loop {
        if let Ok(s) = std::fs::read_to_string(&pidfile)
            && let Ok(p) = s.trim().parse()
        {
            break p;
        }
        assert!(Instant::now() < deadline, "pid file never written");
        std::thread::sleep(Duration::from_millis(5));
    };
    let proc_dir = std::path::PathBuf::from(format!("/proc/{pid}"));
    assert!(proc_dir.exists());
    drop(mt);
    // The unresponsive server is still running when the drop returns: shutdown (and the kill
    // after `shutdown_timeout`) continues on a detached thread. No time threshold.
    assert!(
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z")),
        "drop blocked until the server was gone"
    );
    while proc_dir.exists() {
        assert!(Instant::now() < deadline, "unresponsive server was never killed");
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = std::fs::remove_file(&pidfile);
}

#[cfg(target_os = "linux")]
#[test]
fn shutdown_blocking_kills_unresponsive_server_before_returning() {
    let pidfile = std::env::temp_dir().join(format!("ferrum-lsp-mgr-hang2-{}", std::process::id()));
    let _ = std::fs::remove_file(&pidfile);
    let cfg = ServerConfig {
        command: "sh".into(),
        args: vec!["-c".into(), format!("echo $$ > {}; exec sleep 60", pidfile.display())],
        language_ids: vec!["fake".into()],
        ..Default::default()
    };
    let mut mt = Mt::new(vec![cfg], fast());
    mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "");
    let deadline = Instant::now() + TIMEOUT;
    let pid: u32 = loop {
        if let Ok(s) = std::fs::read_to_string(&pidfile)
            && let Ok(p) = s.trim().parse()
        {
            break p;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    };
    mt.m.shutdown_blocking(Duration::from_millis(200));
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    let _ = std::fs::remove_file(&pidfile);
}

#[test]
fn framing_error_restarts_the_server() {
    let mut mt = Mt::new(vec![fake_config(&[])], fast());
    let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    mt.m.client(&key).unwrap().request_raw("fake/script", json!({"actions": [{"raw": "Content-Length: zz\r\n\r\n"}]}));
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Error(_), .. }).then_some(()));
    mt.wait(|e| matches!(e, ManagerEvent::ServerRestarting { .. }).then_some(()));
    mt.wait(|e| matches!(e, ManagerEvent::ServerStarted { restart: true, .. }).then_some(()));
}

#[test]
fn settings_reach_server() {
    let mut mt = Mt::new(vec![fake_config(&[])], fast());
    mt.m.set_settings(json!({"fake": {"a": 1}}));
    let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    let id = mt.m.client(&key).unwrap().request_raw("fake/received", Value::Null);
    let r = mt.wait(|e| match e {
        ManagerEvent::Lsp { event: LspEvent::Response { id: i, result, .. }, .. } if *i == id => Some(result.clone()),
        _ => None,
    });
    let v = r.unwrap();
    let cfg = v.as_array().unwrap().iter().find(|m| m["method"] == "workspace/didChangeConfiguration").unwrap();
    assert_eq!(cfg["params"]["settings"], json!({"fake": {"a": 1}}));
}

/// The command check runs before the spawn: a refusal is reported once and nothing runs;
/// an accepted check spawns the program it returns (an absolute path).
#[test]
fn command_check_refuses_or_resolves_before_spawning() {
    let mut mt = Mt::new(vec![fake_config(&[])], fast());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<std::path::PathBuf>::new()));
    let s2 = seen.clone();
    mt.m.set_command_check(std::sync::Arc::new(move |_cfg, root| {
        s2.lock().unwrap().push(root.to_path_buf());
        Err(ferrum_lsp::ProgramError::Refused("not allowed here".into()))
    }));
    let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
    let reason = mt.wait(|e| match e {
        ManagerEvent::ServerRefused { reason, .. } => Some(reason.clone()),
        _ => None,
    });
    assert_eq!(reason, "not allowed here");
    assert_eq!(mt.m.status(&key), Some(ServerStatus::GivenUp));
    assert!(mt.m.client(&key).is_none(), "nothing was spawned");
    assert_eq!(seen.lock().unwrap().as_slice(), &[root()]);
    // Accepting: the returned program is what runs.
    let mut mt = Mt::new(vec![fake_config(&[])], fast());
    let real = fake_config(&[]).command;
    mt.m.set_command_check(std::sync::Arc::new(move |cfg, _| Ok(std::path::PathBuf::from(&cfg.command))));
    let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    assert!(mt.m.client(&key).is_some());
    assert!(std::path::Path::new(&real).is_absolute());
}

/// A config with alternatives: the first command line whose program the check finds is the one
/// that runs, a refusal ends the search, and when none is found the first one is reported.
#[test]
fn alternatives_are_checked_in_order_and_the_first_found_runs() {
    use ferrum_lsp::ProgramError::{NotFound, Refused};
    type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<String>, usize)>>>;
    let config = || ServerConfig {
        command: "first".into(),
        args: vec!["serve".into()],
        alternatives: vec![("second".into(), vec!["--stdio".into()]), ("third".into(), vec![])],
        language_ids: vec!["fake".into()],
        ..Default::default()
    };
    let with = |found: &'static [&'static str], refused: &'static str| {
        let mut mt = Mt::new(vec![config()], fast());
        let seen: Seen = Default::default();
        let s2 = seen.clone();
        mt.m.set_command_check(std::sync::Arc::new(move |cfg, _| {
            s2.lock().unwrap().push((cfg.command.clone(), cfg.args.clone(), cfg.alternatives.len()));
            if cfg.command == refused {
                Err(Refused("not allowed here".into()))
            } else if found.contains(&cfg.command.as_str()) {
                Ok(std::path::PathBuf::from(fake_bin()))
            } else {
                Err(NotFound(format!("`{}` was not found", cfg.command)))
            }
        }));
        let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
        (mt, seen, key)
    };
    let checked = |seen: &Seen| seen.lock().unwrap().iter().map(|(c, _, _)| c.clone()).collect::<Vec<_>>();

    // The first is found: nothing else is asked.
    let (mut mt, seen, key) = with(&["first", "second"], "");
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    assert!(mt.m.client(&key).is_some());
    assert_eq!(checked(&seen), ["first"]);

    // Only a later one is found: it runs, with its own arguments and the ones after it.
    let (mut mt, seen, key) = with(&["second", "third"], "");
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    assert!(mt.m.client(&key).is_some());
    assert_eq!(*seen.lock().unwrap(), [("first".to_string(), vec!["serve".to_string()], 2), ("second".to_string(), vec!["--stdio".to_string()], 1)]);

    // None is found: the first one is the one reported, once.
    let (mut mt, seen, key) = with(&[], "");
    let command = mt.wait(|e| match e {
        ManagerEvent::ServerNotInstalled { command, .. } => Some(command.clone()),
        _ => None,
    });
    assert_eq!(command, "first");
    assert_eq!(mt.m.status(&key), Some(ServerStatus::NotInstalled));
    assert!(mt.m.client(&key).is_none());
    assert_eq!(checked(&seen), ["first", "second", "third"]);
    mt.drain_now();
    assert!(!mt.buf.iter().any(|e| matches!(e, ManagerEvent::ServerNotInstalled { .. })), "{:?}", mt.buf);

    // A refusal ends the search: the one after it is not started in its place.
    let (mut mt, seen, key) = with(&["third"], "second");
    let reason = mt.wait(|e| match e {
        ManagerEvent::ServerRefused { reason, .. } => Some(reason.clone()),
        _ => None,
    });
    assert_eq!(reason, "not allowed here");
    assert!(mt.m.client(&key).is_none());
    assert_eq!(checked(&seen), ["first", "second"]);

    // A later start asks again from the first: what was found before is not remembered.
    let (mut mt, seen, key) = with(&["second"], "");
    mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    assert!(mt.m.restart(&key));
    mt.wait(|e| matches!(e, ManagerEvent::ServerStarted { restart: true, .. }).then_some(()));
    assert_eq!(checked(&seen), ["first", "second", "first", "second"]);
}

/// A program the embedder installed and the system cannot execute: said once, never restarted,
/// reported as not installed. The same failures of any other program are handled as before.
#[cfg(unix)]
#[test]
fn an_installed_program_that_cannot_run_is_reported_once_and_not_restarted() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = |name: &str, text: &str| {
        let p = dir.path().join(name);
        std::fs::write(&p, text).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        p
    };
    // What a glibc program says on a system whose C library is too old, then exit 1.
    let old_libc = script(
        "old-libc",
        "#!/bin/sh\necho \"$0: /lib/x86_64-linux-gnu/libc.so.6: version \\`GLIBC_2.34' not found (required by $0)\" >&2\nexit 1\n",
    );
    // A file whose loader does not exist: the spawn itself fails (no such file).
    let no_loader = script("no-loader", "#!/nonexistent/ld-linux-x86-64.so.2\n");
    // A program that just crashes without such a message.
    let crashes = script("crashes", "#!/bin/sh\necho 'panicked at src/main.rs' >&2\nexit 101\n");
    let start = |program: &std::path::Path, own: bool| {
        let cfg = ServerConfig { command: "srv".into(), language_ids: vec!["fake".into()], ..Default::default() };
        let mut mt = Mt::new(vec![cfg], fast());
        let p = program.to_path_buf();
        mt.m.set_command_check(std::sync::Arc::new(move |_, _| Ok(p.clone())));
        let store = dir.path().to_path_buf();
        mt.m.set_own_programs(std::sync::Arc::new(move |p| own && p.starts_with(&store)));
        let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
        (mt, key)
    };
    let cannot = |e: &ManagerEvent| match e {
        ManagerEvent::ServerCannotRun { command, reason, .. } => Some((command.clone(), reason.clone())),
        _ => None,
    };

    let (mut mt, key) = start(&old_libc, true);
    let (command, reason) = mt.wait(cannot);
    assert_eq!(command, "srv");
    assert!(reason.contains("GLIBC_2.34' not found"), "{reason}");
    assert_eq!(mt.m.status(&key), Some(ServerStatus::NotInstalled));
    std::thread::sleep(Duration::from_millis(150)); // negative check: let any restart surface
    mt.drain_now();
    assert!(!mt.buf.iter().any(|e| matches!(e, ManagerEvent::ServerRestarting { .. } | ManagerEvent::ServerStarted { restart: true, .. } | ManagerEvent::ServerCannotRun { .. })), "{:?}", mt.buf);

    let (mut mt, key) = start(&no_loader, true);
    let (_, reason) = mt.wait(cannot);
    assert!(reason.contains("No such file or directory"), "{reason}");
    assert_eq!(mt.m.status(&key), Some(ServerStatus::NotInstalled));
    assert!(mt.m.client(&key).is_none());

    // Not the embedder's program: the crash path, with its restarts.
    let (mut mt, _) = start(&old_libc, false);
    mt.wait(|e| matches!(e, ManagerEvent::ServerRestarting { .. }).then_some(()));
    assert!(!mt.buf.iter().any(|e| cannot(e).is_some()));
    // The embedder's program that fails for another reason: the crash path too.
    let (mut mt, _) = start(&crashes, true);
    mt.wait(|e| matches!(e, ManagerEvent::ServerRestarting { .. }).then_some(()));
    assert!(!mt.buf.iter().any(|e| cannot(e).is_some()));
}

/// The servers started from a program that is to be removed are stopped, each with a flag that
/// says when its process is gone, and stay stopped (a document opened meanwhile starts nothing)
/// until a restart; a server started from any other program keeps running.
#[test]
fn servers_of_a_program_are_stopped_and_stay_stopped_until_a_restart() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let (mine, theirs) = (dir.path().join(format!("store-copy{ext}")), dir.path().join(format!("on-path{ext}")));
    std::fs::copy(fake_bin(), &mine).unwrap();
    std::fs::copy(fake_bin(), &theirs).unwrap();
    let cfg = |command: &str, lang: &str| ServerConfig { command: command.into(), language_ids: vec![lang.into()], ..fake_config(&[]) };
    let mut mt = Mt::new(vec![cfg("mine", "fake"), cfg("theirs", "other")], fast());
    let (m2, t2) = (mine.clone(), theirs.clone());
    mt.m.set_command_check(std::sync::Arc::new(move |c, _| if c.command == "mine" { Ok(m2.clone()) } else { Ok(t2.clone()) }));
    let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
    let other = mt.m.did_open(&root(), &uri("/tmp/a.other"), "other", 1, "").unwrap();
    for _ in 0..2 {
        mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    }
    let pid = mt.m.client(&key).unwrap().process_id();

    let stopped = mt.m.stop_programs(&|p| p == mine);
    assert_eq!(stopped.iter().map(|(k, _)| k).collect::<Vec<_>>(), [&key]);
    assert!(mt.m.client(&key).is_none());
    assert!(mt.m.client(&other).is_some(), "another program's server keeps running");
    let deadline = Instant::now() + TIMEOUT;
    while !stopped[0].1.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the stopped server did not end");
        std::thread::sleep(Duration::from_millis(5));
    }
    #[cfg(target_os = "linux")]
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists(), "process {pid} is still there");
    let _ = pid;
    // The file can go now, on every system.
    std::fs::remove_file(&mine).unwrap();

    // It stays stopped: a poll, and a document opened meanwhile, start nothing.
    mt.drain_now();
    mt.buf.clear();
    mt.m.did_open(&root(), &uri("/tmp/b.fake"), "fake", 1, "");
    std::thread::sleep(Duration::from_millis(150)); // negative check: let any restart surface
    mt.drain_now();
    assert!(mt.m.client(&key).is_none());
    assert!(!mt.buf.iter().any(|e| matches!(e, ManagerEvent::ServerStarted { .. } | ManagerEvent::ServerRestarting { .. } | ManagerEvent::ServerNotInstalled { .. })), "{:?}", mt.buf);
    // Asked again, nothing runs from that program: nothing to stop.
    assert!(mt.m.stop_programs(&|p| p == mine).is_empty());

    // The restart looks for the program again: it is gone, and once it is back the server runs.
    assert!(mt.m.restart(&key));
    mt.wait(|e| matches!(e, ManagerEvent::ServerNotInstalled { .. }).then_some(()));
    assert_eq!(mt.m.status(&key), Some(ServerStatus::NotInstalled));
    std::fs::copy(fake_bin(), &mine).unwrap();
    assert!(mt.m.restart(&key));
    mt.wait(|e| matches!(e, ManagerEvent::ServerStarted { restart: true, .. }).then_some(()));
    assert!(mt.m.client(&key).is_some());
    assert!(mt.m.client(&other).is_some());
}

#[test]
fn the_loader_message_is_the_line_that_names_what_is_missing() {
    use ferrum_lsp::manager::loader_message;
    let l = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let glibc = l(&["warning: something", "rust-analyzer: /lib/libc.so.6: version `GLIBC_2.32' not found (required by rust-analyzer)"]);
    assert_eq!(loader_message(&glibc), Some(glibc[1].as_str()));
    for one in [
        "marksman: error while loading shared libraries: libstdc++.so.6: cannot open shared object file: No such file or directory",
        "Error loading shared library ld-linux-x86-64.so.2: No such file or directory (needed by /home/u/.ferrum-server/lsp/x/y/z)",
        "Error relocating /home/u/x: __strtol_internal: symbol not found",
        "/bin/sh: 1: /home/u/x: Exec format error",
    ] {
        assert_eq!(loader_message(&l(&[one])), Some(one));
    }
    assert_eq!(loader_message(&l(&["thread 'main' panicked at src/main.rs:3", "error: unknown option"])), None);
    assert_eq!(loader_message(&[]), None);
}

/// Only "this file cannot be executed here" counts as cannot-run; what may pass stays a failed
/// start that is tried again.
#[cfg(unix)]
#[test]
fn only_errors_that_cannot_pass_count_as_cannot_execute() {
    use ferrum_lsp::manager::cannot_execute;
    let os = std::io::Error::from_raw_os_error;
    // ENOENT (a missing loader), ENOEXEC, EACCES.
    for code in [2, 8, 13] {
        assert!(cannot_execute(&os(code)), "{:?}", os(code));
    }
    // EAGAIN, ENOMEM, EMFILE, ENFILE, ETXTBSY, EIO, EINTR.
    for code in [11, 12, 24, 23, 26, 5, 4] {
        assert!(!cannot_execute(&os(code)), "{:?}", os(code));
    }
    assert!(!cannot_execute(&std::io::Error::other("something else")));
}

/// An installed program whose spawn fails with an error that may pass (here: a file that is
/// open for writing, `ETXTBSY`) takes the ordinary path: restarts with backoff, no "cannot run".
#[cfg(target_os = "linux")]
#[test]
fn a_spawn_error_that_may_pass_stays_retryable_for_an_installed_program() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("busy");
    std::fs::copy(fake_bin(), &program).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Held open for writing while the manager tries to start it.
    let writer = std::fs::OpenOptions::new().write(true).open(&program).unwrap();
    let cfg = ServerConfig { command: "srv".into(), language_ids: vec!["fake".into()], ..Default::default() };
    let mut mt = Mt::new(vec![cfg], fast());
    let p = program.clone();
    mt.m.set_command_check(std::sync::Arc::new(move |_, _| Ok(p.clone())));
    mt.m.set_own_programs(std::sync::Arc::new(|_| true));
    let key = mt.m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
    // (A kernel that lets a file that is open for writing run starts it at once: then there
    // is nothing to retry, and nothing to say either.)
    let retried = mt.wait(|e| match e {
        ManagerEvent::ServerRestarting { .. } => Some(true),
        ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. } => Some(false),
        ManagerEvent::ServerCannotRun { reason, .. } => panic!("reported as cannot run: {reason}"),
        _ => None,
    });
    if retried {
        assert_eq!(mt.m.status(&key), Some(ServerStatus::Backoff));
        // The writer lets go: the next try starts it.
        drop(writer);
        mt.wait(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    }
    assert!(!mt.buf.iter().any(|e| matches!(e, ManagerEvent::ServerCannotRun { .. })), "{:?}", mt.buf);
}
