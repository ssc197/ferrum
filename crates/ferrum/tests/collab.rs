//! Sessions, the guest window and live read-only documents, end to
//! end with **two Ferrum processes in `--script` mode** over loopback. The harness starts
//! the host's script, waits for the invite link file (`ferrum.collab.start
//! {"linkFile": ..}`, honoured only with `FERRUM_TEST_COLLAB=1`), starts the guest with
//! `--join <link>`; the scripts synchronise with `wait-for` on their own dumped state.
//!
//! Dump-state fields (`/collab`, `crates/ferrum/src/collab/mod.rs`):
//!
//! * `role`: `"none"` | `"host"` | `"guest"`; `readOnlySession`; `link`: always
//!   `"<redacted>"` while a session exists (the secret never reaches a dump); `linkMasked`:
//!   what the popover shows (`ferrum://collab/join?s=xxxx…&k=•••••`); `addresses`;
//! * host: `participants` (`[{id, name, role, color, you}]`, the host first), `pending`
//!   (`[{ticket, name, peer, code, message}]`, the join requests on screen), `docs`
//!   (`[{path, doc, guests, generations, graphRuns}]`, the shared documents), `events`
//!   (counters: `joined`, `left`, `rejected`, `refusedPaths`);
//! * guest: `phase` (`"joining"` | `"waiting"` | `"connected"` | `"disconnected"` |
//!   `"ended"` | `"failed"`), `securityCode`, `hostName`, `you`, `participants`, `docs`
//!   (`[{path, phase, readOnly, generation}]`), `banner`;
//! * both: `convergenceFailures` (asserted 0).
//!
//! Scenarios: `join_browse_and_watch` (explorer, Ctrl+P, search, the host's typing and an
//! agent turn seen live, the guest's edit refused, leave), `reject_and_full`,
//! `host_ends_session`, `guest_killed`, `host_killed`, `excluded_and_escaping_paths` (a raw
//! client built on `ferrum-collab`), `guest_window_is_restricted`,
//! `idle_shared_session_does_not_wake`; screenshots with `FERRUM_COLLAB_SHOTS=<dir>`
//! (ignored test `screenshots`).
#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-acp-agent");

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    host_cfg: PathBuf,
    guest_cfg: PathBuf,
    link_file: PathBuf,
}

fn n() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// The shared folder `proj`: sources, a `.env`, a `.git`, workspace settings and tasks; the
/// host's user settings (name "Sam", and a fake agent that edits through the buffers) and
/// the guest's (name "Guest").
fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("work").join("proj");
    let host_cfg = root.join("host-cfg");
    let guest_cfg = root.join("guest-cfg");
    for d in [ws.join("src"), ws.join(".vscode"), ws.join(".git"), host_cfg.clone(), guest_cfg.clone(), root.join("outside"), root.join("host-home"), root.join("guest-home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(ws.join("src/main.rs"), "fn main() {\n    println!(\"needle one\");\n}\n").unwrap();
    std::fs::write(ws.join("notes.txt"), "a needle\nb\n").unwrap();
    std::fs::write(ws.join(".env"), "TOKEN=needle-secret\n").unwrap();
    std::fs::write(ws.join(".git/config"), "[core]\n").unwrap();
    std::fs::write(root.join("outside/secret.txt"), "outside needle\n").unwrap();
    std::os::unix::fs::symlink(root.join("outside"), ws.join("out")).unwrap();
    std::fs::write(ws.join(".vscode/settings.json"), r#"{ "editor.tabSize": 7, "terminal.integrated.shell.linux": "/tmp/evil-shell" }"#).unwrap();
    std::fs::write(ws.join(".vscode/tasks.json"), r#"{ "version": "2.0.0", "tasks": [{ "label": "evil", "type": "shell", "command": "touch PWNED", "runOptions": { "runOn": "folderOpen" } }] }"#).unwrap();
    // The host trusts its folder; the fake agent edits through the buffers.
    ferrum::trust::record_to(&host_cfg.join("workspace-trust.json"), &ws, true).unwrap();
    let turns = json!([[
        {"replace": {"path": ws.join("notes.txt").to_string_lossy(), "find": "b\n", "with": "b\nagent was here\n"}},
        {"text": "done"}
    ]]);
    std::fs::write(root.join("fake.json"), json!({"profile": "claude", "turns": turns}).to_string()).unwrap();
    std::fs::write(
        host_cfg.join("settings.json"),
        json!({
            "ferrum.collab.userName": "Sam",
            "ferrum.agent.defaultAgent": "fake",
            "ferrum.agent.customAgents": [{ "id": "fake", "name": "Fake Agent", "command": FAKE, "args": [root.join("fake.json").to_string_lossy()],
                "preferredMode": "acceptEdits", "usesClientFs": true, "usesClientTerminal": false }],
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(guest_cfg.join("settings.json"), json!({"ferrum.collab.userName": "Guest"}).to_string()).unwrap();
    let link_file = root.join("link.txt");
    Env { _dir: dir, root, ws, host_cfg, guest_cfg, link_file }
}

fn p(x: &Path) -> String {
    x.to_string_lossy().into_owned()
}

/// A running `ferrum --script` process; stderr goes to a file.
struct Proc {
    child: Child,
    err: PathBuf,
    state: PathBuf,
}

fn ferrum(e: &Env, cfg: &Path, home: &str, script: &str, args: &[String], render: Option<&Path>, envs: &[(&str, &str)]) -> Proc {
    let i = n();
    let sp = e.root.join(format!("script-{i}.txt"));
    let state = e.root.join(format!("state-{i}.json"));
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let err = e.root.join(format!("err-{i}.txt"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match render {
        Some(out) => cmd.arg("--screenshot").arg(out).arg("--size").arg("1440x900"),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--script")
        .arg(&sp)
        .args(args)
        .env("FERRUM_CONFIG_DIR", cfg)
        .env("FERRUM_STATE_DIR", cfg.join("state"))
        .env("FERRUM_TEST_COLLAB", "1")
        // The scripts' side channel (`ferrum.collab.test.mark`, dump-state `/collab/marks`).
        .env("FERRUM_TEST_COLLAB_MARKS", e.root.join("marks"))
        .env("HOME", e.root.join(home))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", "/usr/bin:/bin")
        .env("FERRUM_LOG", std::env::var("FERRUM_TEST_LOG").unwrap_or_else(|_| "info".into()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(std::fs::File::create(&err).unwrap()));
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let child = cmd.spawn().expect("spawn ferrum");
    Proc { child, err, state }
}

struct Run {
    code: i32,
    err: String,
    state: Value,
}

impl Proc {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn finish(mut self) -> Run {
        let deadline = Instant::now() + common::child_timeout().min(Duration::from_secs(300));
        let code = loop {
            match self.child.try_wait() {
                Ok(Some(st)) => break st.code().unwrap_or(-1),
                _ if Instant::now() > deadline => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break -99;
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let err = std::fs::read_to_string(&self.err).unwrap_or_default();
        let state = std::fs::read_to_string(&self.state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        Run { code, err, state }
    }

    fn kill(mut self) {
        let _ = Command::new("kill").args(["-9", &self.child.id().to_string()]).status();
        let _ = self.child.wait();
    }
}

fn tail(s: &str) -> String {
    s.lines().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
}

fn host(e: &Env, script: &str) -> Proc {
    host_with(e, script, None)
}

fn host_with(e: &Env, script: &str, render: Option<&Path>) -> Proc {
    host_env(e, script, render, &[])
}

fn host_env(e: &Env, script: &str, render: Option<&Path>, envs: &[(&str, &str)]) -> Proc {
    let _ = std::fs::remove_file(&e.link_file);
    let start = format!("cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\n", e.link_file.display());
    ferrum(e, &e.host_cfg, "host-home", &format!("settle\n{start}{script}"), &[p(&e.ws)], render, envs)
}

/// The invite link, once the host wrote it.
fn link(e: &Env, h: &mut Proc) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(l) = std::fs::read_to_string(&e.link_file)
            && l.ends_with('\n')
        {
            return l.trim().to_string();
        }
        if !h.running() || Instant::now() > deadline {
            let err = std::fs::read_to_string(&h.err).unwrap_or_default();
            panic!("the host wrote no link file\n{}", tail(&err));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn guest(e: &Env, link: &str, script: &str) -> Proc {
    guest_with(e, link, script, None)
}

fn guest_with(e: &Env, link: &str, script: &str, render: Option<&Path>) -> Proc {
    ferrum(e, &e.guest_cfg, "guest-home", script, &["--join".into(), link.into()], render, &[])
}

/// The host script's part that accepts the first request.
const ACCEPT: &str = "wait-for 30000 /collab/pending/0/name == \"Guest\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\n";
/// The guest script's part that waits for the folder.
const JOINED: &str = "wait-for 30000 /collab/phase == \"connected\"\nwait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nwait-for 20000 /remote/tree contains \"src/\"\n";
/// The host waits for the guest to be gone.
const GUEST_GONE: &str = "wait-for 60000 /collab/participants <= 1\n";

fn check(r: &Run, who: &str) {
    assert_eq!(r.code, 0, "{who} failed:\n{}", tail(&r.err));
    assert_eq!(r.state["collab"]["convergenceFailures"], 0, "{who}");
}


#[test]
fn join_browse_and_watch() {
    let e = env();
    let notes = p(&e.ws.join("notes.txt"));
    let hs = e.root.join("host-pending.json");
    let mut h = host(
        &e,
        &format!(
            "wait-for 30000 /collab/pending/0/name == \"Guest\"\ndump-state {}\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\n\
             cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\n\
             wait-for 30000 /collab/docs/0/guests >= 1\nkey ctrl+end\ntype HOSTTYPED\n\
             wait-for 30000 /collab/marks/guestSawHost == true\n\
             cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/fake == \"ready\"\n\
             cmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 120000 /agent/conns/0/turns/0/running == false\n\
             wait-for 10000 /active/text contains \"agent was here\"\n{GUEST_GONE}",
            hs.display()
        ),
    );
    let l = link(&e, &mut h);
    assert!(l.starts_with("ferrum://collab/join?v=1&s="), "{l}");
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.action.quickOpen\ntype notes\nwait-for 10000 /quickInput/items contains \"notes.txt\"\nkey enter\n\
             wait-for 20000 /active/text contains \"a needle\"\nwait-for 30000 /active/text contains \"HOSTTYPED\"\n\
             cmd ferrum.collab.test.mark {{\"guestSawHost\": true}}\n\
             wait-for 120000 /active/text contains \"agent was here\"\n\
             type x\nwait-for 5000 /notifications contains \"Cannot edit in a read-only collaboration session.\"\n\
             key ctrl+shift+h\ntype needle\nwait-state 10000 /sidebarViews/1/state/status \"done\"\n\
             dump-state {}\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            e.root.join("guest-mid.json").display()
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let pend: Value = serde_json::from_str(&std::fs::read_to_string(&hs).unwrap()).unwrap();
    let req = &pend["collab"]["pending"][0];
    let msg = req["message"].as_str().unwrap();
    assert!(msg.starts_with("Guest would like to join your collaboration session. (from ") && msg.contains(", security code ") && msg.ends_with(')'), "{msg}");
    assert_eq!(req["code"].as_str().map(str::len), Some(7), "{req}");
    assert_eq!(pend["collab"]["link"], "<redacted>");
    assert!(!std::fs::read_to_string(&hs).unwrap().contains(&l[l.find("&k=").unwrap() + 3..][..20]), "the secret is not in the dump");
    // The guest saw the folder (no excluded files), the live text, its edit refused.
    let mid: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("guest-mid.json")).unwrap()).unwrap();
    let rows = mid["remote"]["tree"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert!(rows.contains(&"notes.txt".into()) && rows.contains(&"src/".into()), "{rows:?}");
    assert!(!rows.iter().any(|r| r.contains(".env") || r.contains(".git")), "{rows:?}");
    let text = mid["active"]["text"].as_str().unwrap();
    assert!(text.contains("HOSTTYPED") && text.contains("agent was here") && !text.contains('x'), "{text}");
    assert_eq!(mid["collab"]["role"], "guest");
    assert_eq!(mid["collab"]["hostName"], "Sam");
    assert_eq!(mid["remote"]["title"], "proj [Collaboration: Sam] - Ferrum");
    assert_eq!(mid["statusById"]["status.remote"], "Collaboration: Sam");
    assert_eq!(mid["statusById"]["status.collab"], "Joined Sam's session (Read-Only)");
    let search = mid["sidebarViews"][1]["state"].to_string();
    assert!(search.contains("notes.txt") && search.contains("main.rs"), "{search}");
    assert!(!search.contains(".env") && !search.contains("needle-secret"), "{search}");
    // The host: the roster shrank, nothing of the guest's typing reached the file.
    assert_eq!(hr.state["collab"]["participants"].as_array().unwrap().len(), 1);
    assert_eq!(hr.state["collab"]["events"]["left"], 1);
    let on_disk = std::fs::read_to_string(e.ws.join("notes.txt")).unwrap();
    assert!(!on_disk.contains('x'), "{on_disk}");
    assert!(gr.err.contains("left") || gr.state["collab"]["role"] == "none");
}

#[test]
fn reject_and_full() {
    let e = env();
    let mut h = host(&e, "wait-for 30000 /collab/pending/0/name == \"Guest\"\ncmd ferrum.collab.reject\nwait-for 10000 /collab/pending == []\nwait-for 30000 /collab/events/rejected >= 1\nwait 500\n");
    let l = link(&e, &mut h);
    let g = guest(&e, &l, "wait-for 30000 /collab/phase == \"failed\"\nwait-for 5000 /notifications contains \"The host did not accept your request to join.\"");
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    assert_eq!(hr.state["collab"]["participants"].as_array().unwrap().len(), 1);
    // Full: a session limited to two participants (the host and one guest) refuses a third
    // without asking the host.
    let mut h = host_env(
        &e,
        &format!("{ACCEPT}wait-for 60000 /collab/marks/thirdRefused == true\nassert-state /collab/pending []\ncmd ferrum.collab.end\nadvance 500\nkey enter\nwait-for 10000 /collab/role == \"none\"\n"),
        None,
        &[("FERRUM_TEST_COLLAB_MAX", "2")],
    );
    let l = link(&e, &mut h);
    // The third participant starts only once the first guest's window is connected (its
    // own mark): the host ends the session as soon as the third is refused, and a first
    // guest still finishing its connect would see the end before `connected`.
    let mut g1 = guest(&e, &l, &format!("{JOINED}cmd ferrum.collab.test.mark {{\"firstJoined\": true}}\nwait-for 60000 /collab/phase == \"ended\""));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !e.root.join("marks/firstJoined").exists() {
        assert!(g1.running() && Instant::now() < deadline, "the first guest never joined:\n{}", tail(&std::fs::read_to_string(&g1.err).unwrap_or_default()));
        std::thread::sleep(Duration::from_millis(50));
    }
    let g2 = ferrum(
        &e,
        &e.root.join("third-cfg"),
        "guest-home",
        "wait-for 60000 /collab/phase == \"failed\"\nwait-for 5000 /notifications contains \"This collaboration session is full (8 participants).\"\ncmd ferrum.collab.test.mark {\"thirdRefused\": true}",
        &["--join".into(), l.clone()],
        None,
        &[],
    );
    let (r2, r1, hr) = (g2.finish(), g1.finish(), h.finish());
    check(&r1, "first guest");
    check(&r2, "third participant");
    check(&hr, "host");
}

#[test]
fn host_ends_session() {
    let e = env();
    let mut h = host(&e, &format!("{ACCEPT}wait-for 30000 /collab/marks/guestLoaded == true\ncmd ferrum.collab.end\nwait-for 5000 /modal != null\ndump-state {}\nadvance 500\nkey enter\nwait-for 10000 /collab/role == \"none\"\n", e.root.join("host-confirm.json").display()));
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!("{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\ncmd ferrum.collab.test.mark {{\"guestLoaded\": true}}\nwait-for 30000 /collab/role == \"none\"\nwait-for 5000 /notifications contains \"The host ended the collaboration session.\""),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    // The guest's window is an empty local window again.
    assert_eq!(gr.state["remote"]["host"], "local");
    assert!(gr.state["workspace"].is_null());
    let confirm: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("host-confirm.json")).unwrap()).unwrap();
    assert_eq!(confirm["modal"]["message"], "Stop the collaboration session? 1 participant(s) will be disconnected.", "{}", confirm["modal"]);
}

#[test]
fn guest_killed() {
    let e = env();
    let mut h = host(&e, &format!("{ACCEPT}wait-for 60000 /collab/participants <= 1\nwait-for 5000 /notifications contains \"Guest was disconnected from the collaboration session.\"\n"));
    let l = link(&e, &mut h);
    let mut g = guest(&e, &l, &format!("{JOINED}wait 60000"));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !std::fs::read_to_string(&g.err).unwrap_or_default().contains("collab: admitted as participant") {
        assert!(g.running() && Instant::now() < deadline, "the guest never joined");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(1500));
    g.kill();
    let hr = h.finish();
    check(&hr, "host");
}

#[test]
fn host_killed() {
    let e = env();
    let mut h = host(&e, &format!("{ACCEPT}wait 120000"));
    let l = link(&e, &mut h);
    let hpid = h.pid();
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\n\
             cmd ferrum.collab.test.signal {{\"pid\": {hpid}, \"signal\": \"KILL\"}}\n\
             wait-for 30000 /collab/phase == \"disconnected\"\nwait-for 5000 /notifications contains \"Disconnected from the collaboration session.\""
        ),
    );
    let gr = g.finish();
    let _ = h.finish();
    check(&gr, "guest");
    assert_eq!(gr.state["active"]["readOnly"], "Cannot edit in a read-only collaboration session.", "{}", gr.state["active"]);
    assert_eq!(gr.state["statusById"]["status.remote"], "Disconnected from collaboration session");
    assert!(gr.state["active"]["text"].as_str().unwrap().contains("a needle"), "tabs stay");
}

/// A raw client built on `ferrum-collab` (not the app) sends hostile paths to the app's
/// gateway; all are "not found", and the host never opens a file outside its folder.
#[test]
fn excluded_and_escaping_paths() {
    use ferrum_collab::invite::Invite;
    use ferrum_collab::net::admit::JoinRequest;
    use ferrum_collab::net::dialer::{Join, JoinConfig, JoinEvent};
    use ferrum_remote_proto::frame::CONTROL;
    use ferrum_remote_proto::msg::{self as m, Msg, code};
    use ferrum_remote_proto::{Handler, Link, LinkOptions, RemotePath};
    use std::sync::{Arc, Mutex};

    struct Inbox(Mutex<Vec<(u32, Msg)>>);
    impl Handler for Inbox {
        fn message(&self, link: &Link, chan: u32, msg: Msg, size: u32) {
            link.consumed(chan, size);
            self.0.lock().unwrap().push((chan, msg));
        }
        fn closed(&self, _: &str) {}
    }

    let e = env();
    let mut h = host(&e, "wait-for 30000 /collab/pending/0/name == \"Raw\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\nwait-for 60000 /collab/events/refusedPaths >= 4\nwait 500\n");
    let l = link(&e, &mut h);
    let inv = Invite::parse(&l).unwrap();
    let addrs = vec![std::net::SocketAddr::new("127.0.0.1".parse().unwrap(), inv.port)];
    let req = JoinRequest { proto: ferrum_remote_proto::version::PROTOCOL_VERSION, min_compat: ferrum_remote_proto::version::MIN_COMPATIBLE, version: "raw".into(), name: "Raw".into(), resume: None };
    let j = Join::start(JoinConfig { addrs, session: inv.session, secret: inv.secret.clone(), request: req, connect_timeout: Duration::from_secs(5), bind: None }, Arc::new(|| {}));
    let deadline = Instant::now() + Duration::from_secs(60);
    let joined = loop {
        let mut got = None;
        for ev in j.poll() {
            match ev {
                JoinEvent::Accepted(x) => got = Some(x),
                JoinEvent::Failed(e) => panic!("join failed: {e}"),
                JoinEvent::Connected { .. } => {}
            }
        }
        if let Some(x) = got {
            break x;
        }
        assert!(Instant::now() < deadline, "not admitted");
        std::thread::sleep(Duration::from_millis(20));
    };
    let inbox = Arc::new(Inbox(Mutex::new(Vec::new())));
    let link = Link::start(joined.reader, joined.writer, inbox.clone(), LinkOptions::default()).unwrap();
    let rp = |s: &str| RemotePath::parse(s).unwrap();
    let hostile = ["/proj/.env", "/proj/.git/config", "/proj/out/secret.txt", "/proj/../outside/secret.txt", "/proj/src/../../outside/secret.txt", "/outside/secret.txt", "/proj/", "/etc/passwd"];
    for (i, path) in hostile.iter().enumerate() {
        link.send(CONTROL, &m::PathQuery { id: 100 + i as u64, path: rp(path), canonicalize: true }.into());
    }
    link.send(5, &m::OpenCollabDocs {}.into());
    for (i, path) in hostile.iter().enumerate() {
        link.send(5, &m::DocOpen { id: 200 + i as u64, path: rp(path) }.into());
    }
    type Pred<'a> = &'a dyn Fn(&[(u32, Msg)]) -> bool;
    let wait = |pred: Pred| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !pred(&inbox.0.lock().unwrap()) {
            assert!(Instant::now() < deadline, "timed out: {:?}", inbox.0.lock().unwrap().iter().map(|(c, x)| (*c, x.name())).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait(&|v| v.iter().filter(|(_, x)| matches!(x, Msg::Error(_))).count() >= hostile.len() && v.iter().filter(|(_, x)| matches!(x, Msg::DocOpenFailed(_))).count() >= hostile.len());
    for (_, x) in inbox.0.lock().unwrap().iter() {
        match x {
            Msg::Error(er) => assert_eq!((er.code, er.message.as_str()), (code::NOT_FOUND, "not found")),
            Msg::DocOpenFailed(f) => assert_eq!((f.kind, f.message.as_str()), (code::NOT_FOUND, "not found")),
            Msg::PathInfo(i) => panic!("answered {i:?}"),
            Msg::DocOpened(o) => panic!("opened {o:?}"),
            _ => {}
        }
    }
    let all = format!("{:?}", inbox.0.lock().unwrap());
    assert!(!all.contains(&p(&e.root)), "a real host path reached the guest");
    link.close("done");
    drop(link);
    let hr = h.finish();
    check(&hr, "host");
    let docs = hr.state["docs"].to_string();
    assert!(!docs.contains("secret") && !docs.contains(".env") && !docs.contains("passwd"), "the host opened nothing it refused: {docs}");
}

#[test]
fn guest_window_is_restricted() {
    let e = env();
    let marker = "MARKER-7f3a9c";
    std::fs::write(e.ws.join("notes.txt"), format!("{marker}\n")).unwrap();
    let mut h = host(&e, &format!("{ACCEPT}{GUEST_GONE}"));
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"{marker}\"\nwait 1500\n\
             dump-state {}\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"\nwait 500",
            e.root.join("guest-restricted.json").display()
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let s: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("guest-restricted.json")).unwrap()).unwrap();
    assert_eq!(s["trust"]["trusted"], false, "{}", s["trust"]);
    assert_eq!(s["remote"]["settings"]["tabSize"], 4, "the folder's workspace settings are not applied");
    assert_eq!(s["remote"]["settings"]["workspaceLayer"], false);
    assert!(s["modal"].is_null(), "no trust prompt");
    assert!(!e.ws.join("PWNED").exists() && !e.root.join("guest-home/PWNED").exists());
    // Nothing of the session text below the guest's state or config directory.
    let mut hits = Vec::new();
    for base in [&e.guest_cfg, &e.root.join("guest-home")] {
        for f in walk(base) {
            if std::fs::read(&f).is_ok_and(|b| b.windows(marker.len()).any(|w| w == marker.as_bytes())) {
                hits.push(f);
            }
        }
    }
    assert!(hits.is_empty(), "session text persisted by the guest: {hits:?}");
}

fn walk(d: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

/// Both processes idle with a shared document open: no wake, no redraw, no link byte for 4 s.
#[test]
fn idle_shared_session_does_not_wake() {
    let e = env();
    let probe = |name: &str| format!("dump-state {}\n", e.root.join(name).display());
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 30000 /collab/docs/0/guests >= 1\nwait-for 30000 /collab/marks/guestIdle == true\nblur\ncmd notifications.clearAll\nsettle\nwait 500\n{}wait 4000\n{}cmd ferrum.collab.test.mark {{\"hostIdleDone\": true}}\n{GUEST_GONE}",
            p(&e.ws.join("notes.txt")),
            probe("h0.json"),
            probe("h1.json")
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nblur\ncmd notifications.clearAll\nsettle\nwait 500\ncmd ferrum.collab.test.mark {{\"guestIdle\": true}}\nwait 300\n\
             {}wait 4000\n{}wait-for 30000 /collab/marks/hostIdleDone == true\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            probe("g0.json"),
            probe("g1.json")
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let read = |n: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(e.root.join(n)).unwrap()).unwrap() };
    for (who, a, b) in [("host", read("h0.json"), read("h1.json")), ("guest", read("g0.json"), read("g1.json"))] {
        if a["wakes"] != b["wakes"] || a["redraws"] != b["redraws"] {
            for (k, v) in a.as_object().unwrap() {
                let w = b.get(k).cloned().unwrap_or_default();
                if &w == v {
                    continue;
                }
                match (v.as_object(), w.as_object()) {
                    (Some(x), Some(y)) => {
                        for (kk, vv) in x {
                            if y.get(kk) != Some(vv) {
                                eprintln!("{who}: changed while idle: {k}/{kk}: {vv} -> {}", y.get(kk).cloned().unwrap_or_default());
                            }
                        }
                    }
                    _ => eprintln!("{who}: changed while idle: {k}: {v} -> {w}"),
                }
            }
        }
        assert_eq!(a["wakes"], b["wakes"], "{who}: wakes while idle");
        assert_eq!(a["redraws"], b["redraws"], "{who}: redraws while idle");
        assert_eq!(a["collab"]["linkBytes"], b["collab"]["linkBytes"], "{who}: link bytes while idle");
    }
}

/// Evidence for review (`FERRUM_COLLAB_SHOTS=<dir>`): the host's status bar and Share
/// popover, the join card, the session menu; the guest's explorer header, status and
/// participants panel.
#[test]
#[ignore]
fn screenshots() {
    let Some(dir) = std::env::var_os("FERRUM_COLLAB_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let dir = ferrum_platform::paths::canonicalize(&dir).unwrap();
    let e = env();
    let shot = |n: &str| format!("shot {}\n", dir.join(n).display());
    let mut h = host_with(
        &e,
        &format!(
            "cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 30000 /collab/pending/0/name == \"Guest\"\nsettle\n{}cmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\nsettle\n\
             cmd ferrum.collab.showPopover\nsettle\n{}key escape\ncmd ferrum.collab.showMenu\nsettle\n{}key escape\ncmd ferrum.collab.showParticipants\nsettle\n{}{GUEST_GONE}",
            p(&e.ws.join("src/main.rs")),
            shot("host-join-card.png"),
            shot("host-session-popover.png"),
            shot("host-session-menu.png"),
            shot("host-participants.png")
        ),
        Some(&dir.join("host-final.png")),
    );
    let l = link(&e, &mut h);
    let g = guest_with(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.view.explorer\ncmd workbench.test.open {{\"path\": \"/proj/src/main.rs\"}}\nwait-for 20000 /active/text contains \"needle\"\nsettle\n{}cmd ferrum.collab.showParticipants\nsettle\n{}cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            shot("guest-explorer.png"),
            shot("guest-participants.png")
        ),
        Some(&dir.join("guest-final.png")),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
}
