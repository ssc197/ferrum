//! sessions, the guest window and live read-only documents, end to
//! end with **two Ferrum processes in `--script` mode** over loopback. The harness starts
//! the host's script, waits for the invite link file (`ferrum.collab.start
//! {"linkFile":..}`, honoured only with `FERRUM_TEST_COLLAB=1`), starts the guest with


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
//! * Host `participants[]` also `pendingInput` / `peakPending` (documents-channel bytes
//!   received and not integrated, now and at most), `inbox`, `outbox` (bytes queued for the
//!   guest); host `docs[]` also `maxOpsMsg`, `integratedOps`, `resyncs`; guest `docs[]` also
//!   `dirty` (the host's word), `resets`, `lostChanges`, `checksCompared`, `progressShown`;
//!   `/active` also `bytes`, and `head` / `tail` (200 chars) for documents over 64 KiB.
//! * Host `departed` (`[{id, name}]`, disconnected guests that may rejoin with their
//!   token), `events/rejoined`, `relay` (`{root, connected}` when the host's window is a
//!   remote; `null` otherwise), `sshLink` (`{destination, link: "<redacted>"}` once
//!   `copyLinkSsh` made one), `forward` (`{destination, pid}` of the `ssh -R` meeting point).
//!   Test hooks (`FERRUM_TEST_COLLAB=1` only): `ferrum.collab.test.dropGuest


//!   {"participant": n}`, `FERRUM_TEST_COLLAB_RESUME_MS` (the resume window).


//!
//! Scenarios: `join_browse_and_watch` (explorer, Ctrl+P, search, the host's typing and an
//! agent turn seen live, the guest's edit refused, leave), `reject_and_full`,
//! `host_ends_session`, `guest_killed`, `host_killed`, `excluded_and_escaping_paths` (a raw
//! client built on `ferrum-collab`), `guest_window_is_restricted`,
//! `idle_shared_session_does_not_wake`; screenshots with `FERRUM_COLLAB_SHOTS=<dir>`


//! (ignored test `screenshots`). Editing together: `concurrent_typing_converges`,
//! `undo_on_each_side_touches_only_its_own_edits`, `host_crash_keeps_guest_edits`,
//! `guest_crash_loses_nothing_on_host`, `guest_save_writes_on_host`, `guest_role_changes`,
//! `flooding_guest` and `slow_guest_is_disconnected` (raw clients), `large_file` (64 MiB).
//! Hardening: `url_handler_shows_the_join_prompt_first`, `leave_then_resume_needs_a_new_approval`,
//! `focus_requests_are_rate_limited`, `a_links_ssh_destination_asks_before_signing_in`,
//! `eight_invalid_messages_disconnect`, `session_details_view`, `waiting_states_cost_no_wakes`,
//! `remote_host_idle_session_does_not_wake`, `remote_host_relays_watcher_events`,
//! `remote_host_agent_turn_reaches_the_guest`. dump-state `/sessionView` is the Session view's
//! state (`rows`, `rowRects`, `follow`, `button`) wherever it is; script `rclick-at`.
#![cfg(unix)]

mod common;
mod remote_fakes;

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
    /// Where the host's window is (a remote window shares its folder too).


    kind: HostKind,
    _turn: Turn,
}

/// The scenarios that assert typing latency run alone: with the remote-host scenarios this binary
/// starts enough processes at once to make a p95 bound measure the machine's load.
static TURNS: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[allow(dead_code)] // held for its drop
enum Turn {
    Shared(std::sync::RwLockReadGuard<'static, ()>),
    Alone(std::sync::RwLockWriteGuard<'static, ()>),
}

/// [`env`] for a scenario that measures latency: no other scenario of this binary runs
/// meanwhile.
fn env_alone() -> Env {
    let turn = Turn::Alone(TURNS.write().unwrap_or_else(|e| e.into_inner()));
    env_with(turn)
}

/// The host's window: local, or a remote window over the test server, the fake ssh or the
/// fake docker (`tests/remote_fakes`; the "remote" is this machine).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostKind {
    Local,
    Test,
    Ssh,
    Container,
}

/// The server binary next to the test's `ferrum` (built here once when missing).
fn server_bin() -> PathBuf {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("FERRUM_TEST_SERVER") {
            return PathBuf::from(p);
        }
        let p = PathBuf::from(env!("CARGO_BIN_EXE_ferrum")).with_file_name("ferrum-server");
        if !p.is_file() {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let st = Command::new(cargo).args(["build", "-p", "ferrum-server"]).status().expect("cargo build -p ferrum-server");
            assert!(st.success(), "building ferrum-server failed");
        }
        assert!(p.is_file(), "no server binary at {}", p.display());
        p
    })
    .clone()
}

/// The command line and environment of a host window of `e.kind`.
fn host_window(e: &Env) -> (Vec<String>, Vec<(String, String)>) {
    let remote = |auth: String| vec!["--remote".to_string(), auth, p(&e.ws)];
    match e.kind {
        HostKind::Local => (vec![p(&e.ws)], Vec::new()),
        HostKind::Test => (remote("test+direct:Ubuntu".into()), vec![("FERRUM_TEST_SERVER".into(), p(&server_bin()))]),
        HostKind::Ssh | HostKind::Container => {
            let f = fakes(e);
            let mut envs = f.envs(e);
            envs.push(("FERRUM_SERVER_BIN".into(), p(&server_bin())));
            envs.push(("SHELL".into(), "/bin/sh".into()));
            let l = if e.kind == HostKind::Ssh { remote_fakes::Launcher::Ssh } else { remote_fakes::Launcher::Container };
            (remote(l.authority()), envs)
        }
    }
}

/// The trust key prefix of the host's window.
fn trust_prefix(kind: HostKind) -> Option<String> {
    match kind {
        HostKind::Local => None,
        HostKind::Test => Some("test+Ubuntu".into()),
        HostKind::Ssh => Some(remote_fakes::Launcher::Ssh.key_prefix()),
        HostKind::Container => Some(remote_fakes::Launcher::Container.key_prefix()),
    }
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
    env_with(Turn::Shared(TURNS.read().unwrap_or_else(|e| e.into_inner())))
}

fn env_with(turn: Turn) -> Env {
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
    Env { _dir: dir, root, ws, host_cfg, guest_cfg, link_file, kind: HostKind::Local, _turn: turn }
}

/// [`env`] with the host's window on `kind` (its folder trusted under that host's key).
fn env_on(kind: HostKind) -> Env {
    let mut e = env();
    e.kind = kind;
    if let Some(prefix) = trust_prefix(kind) {
        let key = format!("{prefix}:{}", e.ws.display());
        ferrum::trust::record_key_to(&e.host_cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(&e.ws), true, None).unwrap();
    }
    e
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
    let (args, wenv) = host_window(e);
    // A remote window shares once its folder is open.
    let connect = if e.kind == HostKind::Local { "" } else { "wait-for 60000 /remote/state == \"connected\"\nwait-for 30000 /workspace != null\n" };
    let mut all: Vec<(&str, &str)> = wenv.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    all.extend_from_slice(envs);
    ferrum(e, &e.host_cfg, "host-home", &format!("{connect}settle\n{start}{script}"), &args, render, &all)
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

/// The host script's part that accepts the first request (Accept: read-write).
const ACCEPT: &str = "wait-for 30000 /collab/pending/0/name == \"Guest\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\n";
/// The same with Accept read-only.
const ACCEPT_RO: &str = "wait-for 30000 /collab/pending/0/name == \"Guest\"\ncmd ferrum.collab.accept {\"readOnly\": true}\nwait-for 30000 /collab/participants >= 2\n";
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
            "wait-for 30000 /collab/pending/0/name == \"Guest\"\ndump-state {}\ncmd ferrum.collab.accept {{\"readOnly\": true}}\nwait-for 30000 /collab/participants >= 2\n\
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
             key ctrl+shift+h\nwait-for 5000 /notifications contains \"Replace in files is only available to the host.\"\ncmd workbench.action.chat.open\nwait-for 5000 /notifications contains \"Agents run on the host.\"\ncmd workbench.action.editor.changeEOL\nwait-for 5000 /notifications contains \"Only the host can change this.\"\nkey ctrl+shift+f\ntype needle\nwait-state 10000 /sidebarViews/1/state/status \"done\"\n\
             dump-state {}\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            e.root.join("guest-mid.json").display()
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    // The request as the host saw it: the text of the join request, with the security code.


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
    // A settings file of its own: an empty config directory is a first start, whose written
    // defaults have Collaboration off (the join would be refused before it is tried).
    let third = e.root.join("third-cfg");
    std::fs::create_dir_all(&third).unwrap();
    std::fs::write(third.join("settings.json"), json!({"ferrum.collab.userName": "Third"}).to_string()).unwrap();
    let g2 = ferrum(
        &e,
        &third,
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

/// The IDE title bar's "Agent mode" button (like the command) refuses while this window hosts a
/// session: the window stays the IDE and says why.
#[test]
fn the_agent_mode_button_is_refused_while_hosting() {
    let e = env();
    let h = host(&e, "wait-for 30000 /collab/role == \"host\"\nsettle\nclick-at /titleBar/agentMode\nsettle\n");
    let r = h.finish();
    check(&r, "host");
    assert_eq!(r.state["mode"], "ide");
    assert!(r.state["notifications"].to_string().contains("End the session before switching to Agent Mode"), "{}", r.state["notifications"]);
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
    let mut h = host(&e, &format!("{ACCEPT_RO}wait 120000"));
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
    excluded_and_escaping_paths_on(HostKind::Local);
}

fn excluded_and_escaping_paths_on(kind: HostKind) {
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

    let e = env_on(kind);
    let mut h = host(&e, "wait-for 30000 /collab/pending/0/name == \"Raw\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/events/joined >= 1\nwait-for 60000 /collab/events/refusedPaths >= 4\nwait 500\n");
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
    let hostile = ["/proj/.env", "/proj/.ENV", "/proj/.git/config", "/proj/out/secret.txt", "/proj/../outside/secret.txt", "/proj/src/../../outside/secret.txt", "/outside/secret.txt", "/proj/", "/etc/passwd"];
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
    // A search that names only excluded files reads none of them: nothing
    // found and nothing truncated, whatever their content (`max_results` 0 made the first
    // match anywhere set `truncated`).
    let q = m::SearchQueryW { pattern: ".".into(), regex: true, case_sensitive: false, whole_word: false, include_globs: vec!["**/.env".into(), ".env".into(), "**/.git/**".into()], exclude_globs: vec![], max_results: 0 };
    link.send(9, &m::OpenSearch { root: rp("/proj"), query: q }.into());
    wait(&|v| v.iter().any(|(c, x)| *c == 9 && matches!(x, Msg::SearchDone(_) | Msg::SearchFailed(_))));
    for (c, x) in inbox.0.lock().unwrap().iter() {
        if *c == 9 {
            match x {
                Msg::SearchDone(d) => assert!(!d.truncated && d.files_with_matches == 0, "an excluded file was searched: {d:?}"),
                Msg::SearchFiles(f) => panic!("found {f:?}"),
                _ => {}
            }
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
             cmd notifications.clearAll\ncmd vault.refresh\ncmd vault.unlock\ncmd vault.test.needOpen\nwait 200\n\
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
    // No Vault actions in a guest window (refused before
    // anything starts)
    // (identical toasts coalesce: one refusal shown for the three commands)
    assert_eq!(s["notifications"], serde_json::json!(["The vault is only available to the host."]), "{}", s["notifications"]);
    assert!(s["statusById"].get("status.vault").is_none(), "no Vault item in a guest window: {}", s["statusById"]);
    // and no Vault icon or view in the activity bar and the side bar
    assert!(!s["sidebarViews"].to_string().contains("workbench.view.vault"), "no Vault view in a guest window: {}", s["sidebarViews"]);
    assert!(!s["activityBar"]["buttons"].to_string().contains("workbench.view.vault"), "no Vault icon in a guest window");
    assert_eq!(s["vault"]["started"], false, "Refresh did not start the service");
    assert!(s["quickInput"].is_null(), "Unlock asked nothing");
    assert_eq!(s["vault"]["unlock"]["testOk"], 0, "the action did not run");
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

/// Showing the Vault view in a guest window starts nothing and creates
/// nothing: no service thread, no vault folder in the guest's config.
#[test]
fn guest_window_view_starts_no_vault() {
    let e = env();
    let mut h = host(&e, &format!("{ACCEPT}{GUEST_GONE}"));
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.view.agentCustomizations\ncmd workbench.view.vault\nwait 2500\n\
             dump-state {}\nwait 300",
            e.root.join("guest-view.json").display()
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let s: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("guest-view.json")).unwrap()).unwrap();
    assert_eq!(s["vault"]["started"], false, "the view started the service: {}", s["vault"]);
    assert_eq!(s["vault"]["loaded"], false);
    assert!(s["notifications"].to_string().contains("The vault is only available to the host."), "{}", s["notifications"]);
    assert_ne!(s["sidebarActive"], "workbench.view.vault");
    // (the guest leaves only by exiting: a window that left the session is a plain window)
    assert!(!e.guest_cfg.join("vault").exists(), "the guest made a vault folder");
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
    idle_shared_session_does_not_wake_on(HostKind::Local);
}

/// The same with the host's window on a remote (its folder

/// relayed through its server): nothing wakes either side while idle.
#[test]
fn remote_host_idle_session_does_not_wake() {
    idle_shared_session_does_not_wake_on(HostKind::Test);
}

fn idle_shared_session_does_not_wake_on(kind: HostKind) {
    let e = env_on(kind);
    let probe = |name: &str| format!("dump-state {}\n", e.root.join(name).display());
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 30000 /collab/docs/0/guests >= 1\nwait-for 30000 /collab/marks/guestIdle == true\nblur\ncmd notifications.clearAll\nsettle\nwait-for 10000 /collab/presence/flagTimer == false\nwait 500\n{}wait 4000\n{}cmd ferrum.collab.test.mark {{\"hostIdleDone\": true}}\n{GUEST_GONE}",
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
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nblur\ncmd notifications.clearAll\nsettle\nwait-for 10000 /collab/presence/flagTimer == false\nwait 500\ncmd ferrum.collab.test.mark {{\"guestIdle\": true}}\nwait-for 10000 /collab/presence/remote/0/sels == []\nwait 300\n\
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
        print_idle_changes(who, &a, &b);
        assert_eq!(a["wakes"], b["wakes"], "{kind:?} {who}: wakes while idle");
        assert_eq!(a["redraws"], b["redraws"], "{who}: redraws while idle");
        assert_eq!(a["collab"]["linkBytes"], b["collab"]["linkBytes"], "{who}: link bytes while idle");
    }
}

/// What changed in a dump between two idle probes (printed when something woke).
fn print_idle_changes(who: &str, a: &Value, b: &Value) {
    if a["wakes"] == b["wakes"] && a["redraws"] == b["redraws"] {
        return;
    }
    eprintln!("{who}: notifications at the start: {}", a["notifications"]);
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

// ------------------------------------------------------------------ editing together

/// A dump written by a script (`dump-state <path>`).
fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

/// `n` words `<p>00word `, `<p>01word `, ... typed one `type` line each, with a short pause
/// between them (the pause lets the other side's ops arrive while this side types).
fn typing(prefix: &str, n: usize, pause: u64) -> (String, Vec<String>) {
    let words: Vec<String> = (0..n).map(|i| format!("{prefix}{i:02}word ")).collect();
    let mut s = String::new();
    for w in &words {
        s.push_str(&format!("type {}\nkey space\nwait {pause}\n", w.trim_end()));
    }
    (s, words)
}

fn undo_all(n: usize) -> String {
    "key ctrl+z\n".repeat(n)
}

fn mark(k: &str) -> String {
    format!("cmd ferrum.collab.test.mark {{\"{k}\": true}}\n")
}

fn wait_mark(k: &str) -> String {
    format!("wait-for 120000 /collab/marks/{k} == true\n")
}

fn js(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

/// Wait until a file the scripts mark exists (or fail with the process's log).
fn await_mark(e: &Env, k: &str, procs: &mut [&mut Proc]) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !e.root.join("marks").join(k).exists() {
        for pr in procs.iter_mut() {
            assert!(pr.running(), "a process ended before mark {k}:\n{}", tail(&std::fs::read_to_string(&pr.err).unwrap_or_default()));
        }
        assert!(Instant::now() < deadline, "no mark {k}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The text with only the guest's words: what is left of the converged text once every
/// host word is gone. The guest typed `g*` at the end of the file and `G*` at the start of
/// its second line.
fn guest_only_text(original: &str, g1: &[String], g2: &[String]) -> String {
    let (first, rest) = original.split_once('\n').unwrap();
    format!("{first}\n{}{rest}{}", g2.concat(), g1.concat())
}

/// Both sides type 500 keys at once, at the same

/// position (the end of the file) and at different ones (the start of the file / its
/// second line); both texts end equal, no convergence failure, words whole; then each side's
/// undo removes only its own text (the host's first, then the guest's: the original comes
/// back on both).
#[test]
fn concurrent_typing_converges() {
    concurrent_typing_converges_on(HostKind::Local);
}

fn concurrent_typing_converges_on(kind: HostKind) {
    let e = env_on(kind);
    let original = std::fs::read_to_string(e.ws.join("notes.txt")).unwrap();
    let notes = p(&e.ws.join("notes.txt"));
    let (h1, hw1) = typing("h", 25, 3);
    let (h2, hw2) = typing("H", 25, 3);
    let (g1, gw1) = typing("g", 25, 3);
    let (g2, gw2) = typing("G", 25, 3);
    let d = |n: &str| e.root.join(n);
    let guest_only = guest_only_text(&original, &gw1, &gw2);
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n{}{}\
             key ctrl+end\n{h1}key ctrl+home\n{h2}{}{}\
             wait-for 60000 /active/text contains \"{}\"\nwait-for 60000 /active/text contains \"{}\"\nwait 500\ndump-state {}\n{}{}\
             {}wait-for 60000 /active/text == {}\nwait 300\ndump-state {}\n{}{}\
             wait-for 60000 /active/text == {}\nwait 300\ndump-state {}\n{GUEST_GONE}",
            wait_mark("guestReady"),
            mark("hostReady"),
            mark("hostTyped"),
            wait_mark("guestTyped"),
            gw1.last().unwrap(),
            gw2.last().unwrap(),
            d("host-conv.json").display(),
            mark("hostConverged"),
            wait_mark("guestConverged"),
            undo_all(150),
            js(&guest_only),
            d("host-undone.json").display(),
            mark("hostUndone"),
            wait_mark("guestUndone"),
            js(&original),
            d("host-final.json").display(),
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /active/readOnly == null\n{}{}\
             key ctrl+end\n{g1}key ctrl+home\nkey down\n{g2}{}{}\
             wait-for 60000 /active/text contains \"{}\"\nwait-for 60000 /active/text contains \"{}\"\nwait 500\ndump-state {}\n{}{}\
             {}wait-for 60000 /active/text == {}\nwait 300\n{}wait-for 60000 /active/text == {}\nwait 300\ndump-state {}\n{}\
             cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestReady"),
            wait_mark("hostReady"),
            mark("guestTyped"),
            wait_mark("hostTyped"),
            hw1.last().unwrap(),
            hw2.last().unwrap(),
            d("guest-conv.json").display(),
            mark("guestConverged"),
            wait_mark("hostConverged"),
            wait_mark("hostUndone"),
            // The host's undo reached the guest: only the guest's words are left.
            js(&guest_only),
            undo_all(150),
            js(&original),
            d("guest-undone.json").display(),
            mark("guestUndone"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let hc = read_json(&d("host-conv.json"));
    let gc = read_json(&d("guest-conv.json"));
    let ht = hc["active"]["text"].as_str().unwrap();
    let gt = gc["active"]["text"].as_str().unwrap();
    assert_eq!(ht, gt, "the texts converged");
    // At different positions every word is whole. At the same position each side's
    // keys keep their order (a subsequence of the text): with one run per keystroke
    // integrated live, the other side's concurrent text may land at a key boundary inside
    // a word (FugueMax keeps concurrent runs whole, not words typed across turns).
    for w in hw2.iter().chain(&gw2) {
        assert_eq!(ht.matches(w.trim_end()).count(), 1, "{w:?} whole, once, in {ht:?}");
    }
    let tail = &ht[ht.find("b\n").unwrap() + 2..];
    for typed in [hw1.concat(), gw1.concat()] {
        let mut it = tail.chars();
        assert!(typed.chars().all(|c| it.any(|x| x == c)), "{typed:?} in order in {tail:?}");
    }
    let typed: usize = [&hw1, &hw2, &gw1, &gw2].iter().map(|v| v.iter().map(String::len).sum::<usize>()).sum();
    assert_eq!(ht.len(), original.len() + typed);
    assert_eq!(hc["collab"]["convergenceFailures"], 0);
    assert_eq!(gc["collab"]["convergenceFailures"], 0);
    assert_eq!(read_json(&d("host-undone.json"))["active"]["text"].as_str().unwrap(), guest_only, "the host's undo kept the guest's text");
    assert_eq!(read_json(&d("guest-undone.json"))["active"]["text"].as_str().unwrap(), original);
    assert_eq!(read_json(&d("host-final.json"))["active"]["text"].as_str().unwrap(), original);
}

/// End to end: edits of both sides interleaved on one line; each side's undo

/// removes exactly its own edits and never the other's, on both sides.
#[test]
fn undo_on_each_side_touches_only_its_own_edits() {
    let e = env();
    let notes = p(&e.ws.join("notes.txt"));
    let t = |s: &str| js(&format!("a needle\nb\n{s}"));
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n{}\
             key ctrl+end\ntype HOSTONE\n{}{}\
             wait-for 30000 /active/text == {}\nkey ctrl+end\nkey space\ntype HOSTTWO\n{}{}\
             wait-for 30000 /active/text == {}\n\
             key ctrl+z\nkey ctrl+z\nkey ctrl+z\nkey ctrl+z\nwait-for 30000 /active/text == {}\n{}{}\
             wait-for 30000 /active/text == {}\nwait 300\n{GUEST_GONE}",
            wait_mark("guestOpen"),
            mark("hostOne"),
            wait_mark("guestOne"),
            t("HOSTONE GUESTONE"),
            mark("hostTwo"),
            wait_mark("guestTwo"),
            t("HOSTONE GUESTONE HOSTTWO GUESTTWO"),
            t(" GUESTONE GUESTTWO"),
            mark("hostUndid"),
            wait_mark("guestUndid"),
            t(""),
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /active/readOnly == null\n{}{}\
             wait-for 30000 /active/text == {}\nkey ctrl+end\nkey space\ntype GUESTONE\n{}{}\
             wait-for 30000 /active/text == {}\nkey ctrl+end\nkey space\ntype GUESTTWO\n{}{}\
             wait-for 30000 /active/text == {}\nkey ctrl+z\nkey ctrl+z\nkey ctrl+z\nkey ctrl+z\n\
             wait-for 30000 /active/text == {}\n{}wait 300\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestOpen"),
            wait_mark("hostOne"),
            t("HOSTONE"),
            mark("guestOne"),
            wait_mark("hostTwo"),
            t("HOSTONE GUESTONE HOSTTWO"),
            mark("guestTwo"),
            wait_mark("hostUndid"),
            t(" GUESTONE GUESTTWO"),
            t(""),
            mark("guestUndid"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
}

/// The guest types, the host's journal has it,

/// the host is killed; the restarted host restores the guest's text from its journal.
#[test]
fn host_crash_keeps_guest_edits() {
    let e = env();
    let notes = p(&e.ws.join("notes.txt"));
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n\
             wait-for 30000 /active/text contains \"GUESTCRASH\"\nwait-for 10000 /active/dirty == true\nwait 1500\nwait-for 10000 /journal/pending == 0\nwait-for 10000 /journal/segments >= 1\n{}wait 120000",
            mark("hostJournaled")
        ),
    );
    let l = link(&e, &mut h);
    let mut g = guest(
        &e,
        &l,
        "wait-for 30000 /collab/phase == \"connected\"\nwait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\n\
         cmd workbench.test.open {\"path\": \"/proj/notes.txt\"}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /active/readOnly == null\n\
         key ctrl+end\ntype GUESTCRASH\nwait-for 120000 /collab/phase == \"disconnected\"\nwait 200",
    );
    await_mark(&e, "hostJournaled", &mut [&mut h, &mut g]);
    h.kill();
    let gr = g.finish();
    check(&gr, "guest");
    assert!(!std::fs::read_to_string(e.ws.join("notes.txt")).unwrap().contains("GUESTCRASH"), "nothing was saved");
    // The host comes back: the journal restores the guest's text into the document.
    let h2 = ferrum(
        &e,
        &e.host_cfg,
        "host-home",
        &format!("settle\ncmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 20000 /journal/restored >= 1\nwait-for 20000 /active/text contains \"GUESTCRASH\"\nwait 300"),
        &[p(&e.ws)],
        None,
        &[],
    );
    let r = h2.finish();
    assert_eq!(r.code, 0, "restarted host:\n{}", tail(&r.err));
    assert_eq!(r.state["active"]["text"].as_str().unwrap(), "a needle\nb\nGUESTCRASH", "{}", r.state["active"]);
    assert_eq!(r.state["active"]["dirty"], true);
}

/// The guest types and is killed; the

/// host keeps the text (dirty, unsaved) and saves it.
#[test]
fn guest_crash_loses_nothing_on_host() {
    let e = env();
    let notes = p(&e.ws.join("notes.txt"));
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n\
             wait-for 30000 /active/text contains \"GUESTLAST\"\n{}{GUEST_GONE}wait 300\nassert-state /active/text \"a needle\\nb\\nGUESTFIRST GUESTLAST\"\nassert-state /active/dirty true\n\
             key ctrl+s\nwait-for 10000 /active/dirty == false\n",
            mark("hostSaw")
        ),
    );
    let l = link(&e, &mut h);
    let mut g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /active/readOnly == null\n\
             key ctrl+end\ntype GUESTFIRST\nwait 50\nkey space\ntype GUESTLAST\nwait 120000"
        ),
    );
    await_mark(&e, "hostSaw", &mut [&mut h, &mut g]);
    g.kill();
    let hr = h.finish();
    check(&hr, "host");
    assert_eq!(std::fs::read_to_string(e.ws.join("notes.txt")).unwrap(), "a needle\nb\nGUESTFIRST GUESTLAST");
}

/// The guest's Ctrl+S is the host's save; the guest's document is clean from

/// the host's word; a file the host cannot write gives the guest the host's failure text.
#[test]
fn guest_save_writes_on_host() {
    guest_save_writes_on_host_on(HostKind::Local);
}

fn guest_save_writes_on_host_on(kind: HostKind) {
    let e = env_on(kind);
    let notes = p(&e.ws.join("notes.txt"));
    let ro = e.ws.join("src/main.rs");
    let mut perm = std::fs::metadata(&ro).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o444);
    std::fs::set_permissions(&ro, perm).unwrap();
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n\
             wait-for 30000 /active/text contains \"SAVEDBYGUEST\"\nwait-for 30000 /active/dirty == false\n{}{GUEST_GONE}",
            mark("hostSaved")
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /active/readOnly == null\n\
             wait-for 10000 /active/dirty == false\nkey ctrl+end\ntype SAVEDBYGUEST\nwait-for 10000 /active/dirty == true\nkey ctrl+s\n{}wait-for 20000 /active/dirty == false\n\
             cmd workbench.test.open {{\"path\": \"/proj/src/main.rs\"}}\nwait-for 20000 /active/text contains \"needle one\"\nwait-for 20000 /active/readOnly == null\nkey ctrl+end\ntype x\nkey ctrl+s\n\
             wait-for 20000 /notifications contains \"The host could not save 'main.rs'\"\nwait-for 10000 /active/dirty == true\n\
             cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            wait_mark("hostSaved"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    assert_eq!(std::fs::read_to_string(e.ws.join("notes.txt")).unwrap(), "a needle\nb\nSAVEDBYGUEST");
    assert!(!std::fs::read_to_string(&ro).unwrap().contains('x'));
}

/// Roles: a read-write guest edits; the host makes it read-only (its

/// edits are refused, the status says so), then read-write again.
#[test]
fn guest_role_changes() {
    let e = env();
    let notes = p(&e.ws.join("notes.txt"));
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}assert-state /collab/participants/1/role \"readWrite\"\ncmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 30000 /collab/docs/0/guests >= 1\n\
             wait-for 30000 /active/text contains \"RWONE\"\ncmd ferrum.collab.makeReadOnly {{\"participant\": 1}}\nwait-for 5000 /collab/participants/1/role == \"readOnly\"\n{}\
             {}cmd ferrum.collab.makeReadWrite {{\"participant\": 1}}\n{}wait-for 30000 /active/text contains \"RWTWO\"\nassert-state /active/text \"a needle\\nb\\nRWONERWTWO\"\n{GUEST_GONE}",
            mark("madeRo"),
            wait_mark("guestRefused"),
            mark("madeRw"),
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}assert-state /collab/readOnly false\ncmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /active/readOnly == null\n\
             key ctrl+end\ntype RWONE\n{}wait-for 10000 /collab/readOnly == true\nwait-for 10000 /active/readOnly != null\nwait-for 10000 /statusById/status.collab contains \"(Read-Only)\"\n\
             type ROTYPED\nwait-for 5000 /notifications contains \"Cannot edit in a read-only collaboration session.\"\n{}{}\
             wait-for 10000 /active/readOnly == null\nkey ctrl+end\ntype RWTWO\nwait 1000\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            wait_mark("madeRo"),
            mark("guestRefused"),
            wait_mark("madeRw"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
}

/// A raw guest built on `ferrum-collab` (not the app): joins, is accepted, and drives one
/// document with the headless `GuestDoc` machine.
#[allow(dead_code)] // `participant` / `resume`: read by some scenarios only
struct RawGuest {
    link: ferrum_remote_proto::Link,
    inbox: std::sync::Arc<RawInbox>,
    participant: u8,
    resume: [u8; 32],
}

struct RawInbox {
    msgs: std::sync::Mutex<Vec<(u32, ferrum_remote_proto::msg::Msg)>>,
    /// Stop granting credit (a guest that does not read).
    stalled: std::sync::atomic::AtomicBool,
}

impl ferrum_remote_proto::Handler for RawInbox {
    fn message(&self, link: &ferrum_remote_proto::Link, chan: u32, msg: ferrum_remote_proto::msg::Msg, size: u32) {
        if !self.stalled.load(std::sync::atomic::Ordering::SeqCst) {
            link.consumed(chan, size);
        }
        self.msgs.lock().unwrap().push((chan, msg));
    }
    fn closed(&self, _: &str) {}
}

/// The raw guest's documents channel.
const RAW_DOCS: u32 = 5;

/// The raw guest's session channel.
const RAW_SESSION: u32 = 7;

/// Dial the link as `name` (presenting `resume` when given) and wait for the host's answer.
fn raw_dial(l: &str, name: &str, resume: Option<[u8; 32]>) -> Result<ferrum_collab::net::dialer::Joined, String> {
    use ferrum_collab::invite::Invite;
    use ferrum_collab::net::admit::JoinRequest;
    use ferrum_collab::net::dialer::{Join, JoinConfig, JoinEvent};
    use std::sync::Arc;
    let inv = Invite::parse(l).unwrap();
    let addrs = vec![std::net::SocketAddr::new("127.0.0.1".parse().unwrap(), inv.port)];
    let req = JoinRequest { proto: ferrum_remote_proto::version::PROTOCOL_VERSION, min_compat: ferrum_remote_proto::version::MIN_COMPATIBLE, version: "raw".into(), name: name.into(), resume };
    let j = Join::start(JoinConfig { addrs, session: inv.session, secret: inv.secret.clone(), request: req, connect_timeout: Duration::from_secs(5), bind: None }, Arc::new(|| {}));
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        for ev in j.poll() {
            match ev {
                JoinEvent::Accepted(x) => return Ok(*x),
                JoinEvent::Failed(e) => return Err(e.to_string()),
                JoinEvent::Connected { .. } => {}
            }
        }
        if Instant::now() > deadline {
            return Err("no answer".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn raw_start(joined: ferrum_collab::net::dialer::Joined) -> RawGuest {
    use std::sync::Arc;
    let (participant, resume) = (joined.participant, joined.resume);
    let inbox = Arc::new(RawInbox { msgs: std::sync::Mutex::new(Vec::new()), stalled: std::sync::atomic::AtomicBool::new(false) });
    let link = ferrum_remote_proto::Link::start(joined.reader, joined.writer, inbox.clone(), ferrum_remote_proto::LinkOptions::default()).unwrap();
    link.send(RAW_DOCS, &ferrum_remote_proto::msg::OpenCollabDocs {}.into());
    link.send(RAW_SESSION, &ferrum_remote_proto::msg::OpenCollabSession {}.into());
    RawGuest { link, inbox, participant, resume }
}

fn raw_join(l: &str, name: &str) -> RawGuest {
    raw_start(raw_dial(l, name, None).unwrap_or_else(|e| panic!("join failed: {e}")))
}

impl RawGuest {
    /// Open `path` and wait for the snapshot.
    fn open(&self, path: &str) -> ferrum_collab::sync::GuestDoc {
        let rp = ferrum_remote_proto::RemotePath::parse(path).unwrap();
        let (mut gd, m) = ferrum_collab::sync::GuestDoc::open(1, rp, Default::default());
        self.link.send(RAW_DOCS, &m);
        let deadline = Instant::now() + Duration::from_secs(60);
        while !gd.is_live() {
            self.pump(&mut gd);
            assert!(Instant::now() < deadline, "the document never loaded: {:?}", gd.phase());
            std::thread::sleep(Duration::from_millis(5));
        }
        gd
    }

    /// Hand what arrived to the machine; send what it has to say.
    fn pump(&self, gd: &mut ferrum_collab::sync::GuestDoc) {
        let msgs: Vec<_> = std::mem::take(&mut *self.inbox.msgs.lock().unwrap());
        for (ch, m) in msgs {
            if ch == RAW_DOCS {
                gd.on_message(m);
            }
        }
        gd.flush();
        for m in gd.take_out() {
            self.link.send_blocking(RAW_DOCS, &m);
        }
    }
}

/// `flooding_guest`: a raw read-write guest sends ops as fast as the link

/// lets it (16 MiB in 2 000 `DocOps`) into the document the host types in. The host's
/// typing latency stays low (p95 under 50 ms: the 4 ms integration budget per turn and the
/// 4 MiB input bound), the bounds hold, and everything converges. 16 MiB typed concurrently
/// with the host leaves no stable version for a floor, so the host restarts the document's
/// graph at 3/4 of `GRAPH_MAX` and resynchronises the guest: its changes

/// in flight then are lost and counted, and everything else arrived.
#[test]
fn flooding_guest() {
    let e = env_alone();
    let notes = p(&e.ws.join("notes.txt"));
    let mut h = host(
        &e,
        &format!(
            "wait-for 30000 /collab/pending/0/name == \"Flood\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\n\
             cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n{}\
             wait-for 60000 /collab/marks/flooding == true\nkey ctrl+home\nbench-type-busy 300 5\ndump-state {}\n{}\
             wait-for 120000 /collab/marks/floodDone == true\nwait 1000\ndump-state {}\n{}wait-for 60000 /collab/participants <= 1\n",
            mark("hostOpened"),
            e.root.join("host-bench.json").display(),
            mark("hostBenchDone"),
            e.root.join("host-flood.json").display(),
            mark("hostChecked"),
        ),
    );
    let l = link(&e, &mut h);
    let raw = raw_join(&l, "Flood");
    let mut gd = raw.open("/proj/notes.txt");
    // The flood starts once the host shows the file: 16 MiB arriving before the host's
    // script has seen "a needle" in its tab would leave `/active/text` null (over 64 KiB)
    // and that wait would never end.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !e.root.join("marks/hostOpened").exists() {
        assert!(Instant::now() < deadline && h.running(), "the host never opened notes.txt:\n{}", tail(&std::fs::read_to_string(&h.err).unwrap_or_default()));
        raw.pump(&mut gd);
        std::thread::sleep(Duration::from_millis(5));
    }
    std::fs::create_dir_all(e.root.join("marks")).unwrap();
    std::fs::write(e.root.join("marks/flooding"), "true").unwrap();
    let chunk = "flood ".repeat(1365) + "\n"; // 8 KiB per op
    let t0 = Instant::now();
    let mut sent = 0usize;
    while sent < 2000 || !e.root.join("marks/hostBenchDone").exists() {
        assert!(t0.elapsed() < Duration::from_secs(120), "flood stuck at {sent} op(s), {:?} {:?}\nhost:\n{}", gd.phase(), gd.stats(), tail(&std::fs::read_to_string(&h.err).unwrap_or_default()));
        raw.pump(&mut gd);
        if !gd.is_live() {
            // Resynchronised: the fresh snapshot is on its way.
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        if sent < 2000 {
            let b = gd.buffer_mut().expect("live");
            let end = b.len_bytes();
            b.edit(&[(end..end, chunk.clone())]);
            sent += 1;
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let flood_secs = t0.elapsed().as_secs_f64();
    std::fs::write(e.root.join("marks/floodDone"), "true").unwrap();
    // Settle: everything integrated on both sides; the last check compared.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !e.root.join("marks/hostChecked").exists() {
        assert!(Instant::now() < deadline && h.running(), "the host never finished");
        raw.pump(&mut gd);
        std::thread::sleep(Duration::from_millis(5));
    }
    let flood = read_json(&e.root.join("host-flood.json"));
    let host_bytes = flood["active"]["bytes"].as_u64().unwrap() as usize;
    let deadline = Instant::now() + Duration::from_secs(60);
    while !gd.is_live() || gd.buffer().unwrap().len_bytes() != host_bytes {
        assert!(Instant::now() < deadline, "the raw guest never caught up: {} of {host_bytes}", gd.buffer().map_or(0, |b| b.len_bytes()));
        raw.pump(&mut gd);
        std::thread::sleep(Duration::from_millis(5));
    }
    let st = gd.stats().clone();
    let text = gd.buffer().unwrap().text();
    raw.link.close("done");
    drop(raw);
    let hr = h.finish();
    check(&hr, "host");
    let bench = read_json(&e.root.join("host-bench.json"))["benchType"].clone();
    eprintln!("flood: {sent} ops in {flood_secs:.2} s, {} resync(s), {} op(s) lost; host typing {bench}", st.resets, st.lost_changes);
    let p95 = bench["p95_ms"].as_f64().unwrap();
    assert!(p95 < 50.0, "host typing p95 {p95} ms while flooded: {bench}");
    assert_eq!(st.convergence_failures, 0, "{st:?}");
    assert!(st.resets <= 2, "{st:?}");
    let doc = &flood["collab"]["docs"][0];
    assert!(doc["maxOpsMsg"].as_u64().unwrap() <= 8 << 20, "{doc}");
    let peak = flood["collab"]["participants"][1]["peakPending"].as_u64().unwrap();
    assert!(peak <= 12 << 20, "pending input per guest bounded (4 MiB window + one message): {peak}");
    assert_eq!(text.matches("flood ").count(), (2000 - st.lost_changes as usize) * 1365, "every op not lost to a resync arrived");
    assert_eq!(flood["active"]["bytes"].as_u64().unwrap() as usize, text.len(), "the host has the same text");
}

/// `slow_guest_is_disconnected`: a guest that stops reading is

/// disconnected once its outbox passes the bound ("connection too slow"; lowered to 2 MiB
/// by `FERRUM_TEST_COLLAB_OUTBOX`); the host never waits for it.


#[test]
fn slow_guest_is_disconnected() {
    let e = env_alone();
    let notes = p(&e.ws.join("notes.txt"));
    let big = "slow ".repeat(52_000); // 260 KB per paste
    let mut script = format!(
        "wait-for 30000 /collab/pending/0/name == \"Slow\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\n\
         cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n\
         wait-for 60000 /collab/marks/stalled == true\n"
    );
    for _ in 0..40 {
        script.push_str(&format!("text {big}\nwait 20\n"));
    }
    script.push_str("wait-for 30000 /collab/participants <= 1\nwait-for 5000 /collab/events/disconnected >= 1\nbench-type-busy 50 5\n");
    let mut h = host_env(&e, &script, None, &[("FERRUM_TEST_COLLAB_OUTBOX", "2097152")]);
    let l = link(&e, &mut h);
    let raw = raw_join(&l, "Slow");
    let mut gd = raw.open("/proj/notes.txt");
    raw.inbox.stalled.store(true, std::sync::atomic::Ordering::SeqCst);
    raw.pump(&mut gd);
    std::fs::create_dir_all(e.root.join("marks")).unwrap();
    std::fs::write(e.root.join("marks/stalled"), "true").unwrap();
    let hr = h.finish();
    // The guest is told why (its session channel still has room while its documents
    // channel is stuck), not only disconnected.
    let notices: Vec<String> = raw.inbox.msgs.lock().unwrap().iter().filter_map(|(c, m)| match m {
        ferrum_remote_proto::msg::Msg::Notice(n) if *c == RAW_SESSION => Some(n.text.clone()),
        _ => None,
    }).collect();
    drop(raw);
    check(&hr, "host");
    assert!(hr.err.contains("connection too slow"), "{}", tail(&hr.err));
    assert!(notices.iter().any(|t| t.contains("connection is too slow")), "the guest was told: {notices:?}");
    eprintln!("slow guest: host typing p95 {} ms after the disconnect", hr.state["benchType"]["p95_ms"]);
    assert!(hr.state["benchType"]["p95_ms"].as_f64().unwrap() < 50.0, "{}", hr.state["benchType"]);
}

/// A 64 MiB file: the guest joins and loads it (with progress),

/// both sides edit at both ends, and a resync loads it again with progress.
#[test]
fn large_file() {
    let e = env();
    let line = "0123456789 the quick brown fox jumps over the lazy dog 0123456789\n"; // 66 bytes
    let n = (64usize << 20) / line.len() + 1;
    std::fs::write(e.ws.join("big.log"), line.repeat(n)).unwrap();
    let size = line.len() * n;
    let big = p(&e.ws.join("big.log"));
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{big}\"}}\nwait-for 60000 /active/bytes == {size}\nwait-for 120000 /collab/docs/0/guests >= 1\n\
             {}key ctrl+home\ntype HOSTSTART\nkey ctrl+end\ntype HOSTEND\n{}\
             wait-for 120000 /active/head contains \"GUESTSTART\"\nwait-for 120000 /active/tail contains \"GUESTEND\"\n{}\
             {}{GUEST_GONE}",
            wait_mark("guestLoaded"),
            mark("hostEdited"),
            mark("hostSaw"),
            wait_mark("guestResynced"),
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/big.log\"}}\nwait-for 120000 /active/bytes == {size}\n{}{}\
             wait-for 60000 /active/head contains \"HOSTSTART\"\nwait-for 60000 /active/tail contains \"HOSTEND\"\nwait-for 20000 /active/readOnly == null\n\
             key ctrl+home\ntype GUESTSTART\nkey ctrl+end\ntype GUESTEND\n{}\
             cmd ferrum.collab.test.resync\nwait-for 120000 /collab/docs/0/resets >= 1\nwait-for 120000 /collab/docs/0/phase == \"Live\"\n\
             wait-for 60000 /active/head contains \"GUESTSTARTHOSTSTART\"\nwait-for 60000 /active/tail contains \"HOSTENDGUESTEND\"\nwait 300\ndump-state {}\n{}\
             cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestLoaded"),
            wait_mark("hostEdited"),
            wait_mark("hostSaw"),
            e.root.join("guest-big.json").display(),
            mark("guestResynced"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let s = read_json(&e.root.join("guest-big.json"));
    assert_eq!(s["active"]["bytes"].as_u64().unwrap() as usize, size + "HOSTSTARTHOSTENDGUESTSTARTGUESTEND".len());
    let progress = s["collab"]["docs"][0]["progressShown"].as_u64().unwrap();
    assert!(progress >= 2, "the load and the resync showed progress: {}", s["collab"]["docs"]);
}

// ------------------------------------------------------------------ presence and follow
//
// Dump-state `/collab/presence` (`crates/ferrum/src/collab/presence.rs`):
//
// * `mine`: this participant's presence as last computed (`{path, doc, sels, topLine,
//   lines}`; `sels` are `[anchor, head]` in chars), or `null` outside a session;
// * `remote`: `[{id, name, color, agent, path, doc, sels, topLine, flag}]` sorted by id: the
//   other participants' carets as this window holds them now (chars, in this window's text),
//   `flag`: the name flag is shown;
// * `flagTimer`: the one-shot name-flag timer is armed; `sent` / `received`: presence
//   messages;
// * `follow`: `{id, name, side, group, notShared, inSync}` while following, else `null`
//   (`inSync`: the followed group shows the participant's file at its top line).
//
// `/collab/participants[]` also has `agent` and `owner`; `/editorGroups/*/tabs[]` has
// `presence` (the ids whose dots the tab shows).

/// A file long enough to scroll.
fn long_file(e: &Env) -> String {
    let text: String = (1..=300).map(|i| format!("// line {i:03} of the long file\n")).collect();
    std::fs::write(e.ws.join("long.rs"), &text).unwrap();
    p(&e.ws.join("long.rs"))
}

fn sels(v: &Value) -> Vec<(u64, u64)> {
    v.as_array().map(|a| a.iter().map(|s| (s[0].as_u64().unwrap(), s[1].as_u64().unwrap())).collect()).unwrap_or_default()
}

fn remote_of(state: &Value, id: u64) -> &Value {
    state["collab"]["presence"]["remote"].as_array().and_then(|a| a.iter().find(|r| r["id"] == id)).unwrap_or_else(|| panic!("no remote {id}: {}", state["collab"]["presence"]))
}

/// Carets are exact after concurrent typing settles. Both sides type at once (at

/// different lines, then at the same position); at quiescence each side holds the other's
/// caret exactly where the other's own caret is, and the name flags are hidden again.
#[test]
fn carets_exact_after_concurrent_typing() {
    let e = env();
    let notes = p(&e.ws.join("notes.txt"));
    let (h1, hw1) = typing("h", 20, 3);
    let (g1, gw1) = typing("g", 20, 3);
    let (h2, hw2) = typing("H", 10, 3);
    let (g2, gw2) = typing("G", 10, 3);
    let d = |n: &str| e.root.join(n);
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n{}{}\
             key ctrl+end\n{h1}{}{}wait-for 60000 /active/text contains \"{}\"\n{}{}key ctrl+end\n{h2}{}{}\
             wait-for 60000 /active/text contains \"{}\"\nwait-for 60000 /active/text contains \"{}\"\nwait 1500\n\
             wait-for 10000 /collab/presence/flagTimer == false\ndump-state {}\n{}{}{GUEST_GONE}",
            wait_mark("guestReady"),
            mark("hostReady"),
            mark("hostTyped"),
            wait_mark("guestTyped"),
            gw1.last().unwrap().trim_end(),
            mark("hostPhase2"),
            wait_mark("guestPhase2"),
            mark("hostTyped2"),
            wait_mark("guestTyped2"),
            hw2.last().unwrap().trim_end(),
            gw2.last().unwrap().trim_end(),
            d("host-carets.json").display(),
            mark("hostDumped"),
            wait_mark("guestDumped"),
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /active/readOnly == null\n{}{}\
             key ctrl+home\nkey down\n{g1}{}{}wait-for 60000 /active/text contains \"{}\"\n{}{}key ctrl+end\n{g2}{}{}\
             wait-for 60000 /active/text contains \"{}\"\nwait-for 60000 /active/text contains \"{}\"\nwait 1500\n\
             wait-for 10000 /collab/presence/flagTimer == false\ndump-state {}\n{}{}cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestReady"),
            wait_mark("hostReady"),
            mark("guestTyped"),
            wait_mark("hostTyped"),
            hw1.last().unwrap().trim_end(),
            mark("guestPhase2"),
            wait_mark("hostPhase2"),
            mark("guestTyped2"),
            wait_mark("hostTyped2"),
            hw2.last().unwrap().trim_end(),
            gw2.last().unwrap().trim_end(),
            d("guest-carets.json").display(),
            mark("guestDumped"),
            wait_mark("hostDumped"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let hs = read_json(&d("host-carets.json"));
    let gs = read_json(&d("guest-carets.json"));
    assert_eq!(hs["active"]["text"], gs["active"]["text"], "the texts converged");
    let text = hs["active"]["text"].as_str().unwrap().to_string();
    for w in hw1.iter().chain(&gw1) {
        assert_eq!(text.matches(w.trim_end()).count(), 1, "{w:?} in {text:?}");
    }
    let typed: usize = [&hw1, &hw2, &gw1, &gw2].iter().map(|v| v.iter().map(String::len).sum::<usize>()).sum();
    assert_eq!(text.len(), "a needle\nb\n".len() + typed);
    let hmine = sels(&hs["collab"]["presence"]["mine"]["sels"]);
    let gmine = sels(&gs["collab"]["presence"]["mine"]["sels"]);
    assert!(!hmine.is_empty() && !gmine.is_empty(), "both have a caret: {hmine:?} {gmine:?}");
    let hg = remote_of(&hs, 1);
    let gh = remote_of(&gs, 0);
    assert_eq!(sels(&hg["sels"]), gmine, "the host holds the guest's caret exactly: {}", hs["collab"]["presence"]);
    assert_eq!(sels(&gh["sels"]), hmine, "the guest holds the host's caret exactly: {}", gs["collab"]["presence"]);
    assert_eq!(hg["path"], "/proj/notes.txt");
    assert_eq!(gh["name"], "Sam");
    assert_eq!(hg["name"], "Guest");
    // Quiescent: the flags are hidden and their timer is not armed.
    assert_eq!(hg["flag"], false);
    assert_eq!(hs["collab"]["presence"]["flagTimer"], false);
    assert_eq!(gs["collab"]["presence"]["flagTimer"], false);
    // The tab of notes.txt carries the other participant's dot on both sides.
    let dots = |s: &Value| s["editorGroups"][0]["tabs"].as_array().unwrap().iter().find(|t| t["title"] == "notes.txt").map(|t| t["presence"].clone()).unwrap_or_default();
    assert_eq!(dots(&hs), json!([1]), "host tab dots");
    assert_eq!(dots(&gs), json!([0]), "guest tab dots");
}

/// A guest follows the host on join; the follow opens the

/// host's file as a preview tab and scrolls to its top line; a key stops it; Follow to the
/// Side keeps the user's group byte-identical while the side group follows; the host's
/// Focus Participants makes the guest follow again.
#[test]
fn presence_and_follow() {
    let e = env();
    let long = long_file(&e);
    let main = p(&e.ws.join("src/main.rs"));
    let d = |n: &str| e.root.join(n);
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}{}cmd workbench.test.open {{\"path\": \"{long}\", \"line\": 200}}\nwait-for 10000 /active/text contains \"line 200\"\nsettle\ndump-state {}\n{}{}\
             cmd workbench.test.open {{\"path\": \"{main}\"}}\nwait-for 10000 /active/text contains \"needle one\"\nkey down\nkey end\n{}{}\
             cmd workbench.test.open {{\"path\": \"{long}\", \"line\": 40}}\nsettle\nwait 300\n{}{}\
             cmd ferrum.collab.focus\n{}{GUEST_GONE}",
            wait_mark("guestJoined"),
            d("host-at-200.json").display(),
            mark("hostAt200"),
            wait_mark("guestStopped"),
            mark("hostAtMain"),
            wait_mark("sideSeen"),
            mark("hostAt40"),
            wait_mark("sideDone"),
            wait_mark("guestFocused"),
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}wait-for 10000 /notifications contains \"You are following Sam. Type or click to stop.\"\nwait-for 10000 /collab/presence/follow/id == 0\n{}{}\
             wait-for 30000 /active/path contains \"long.rs\"\nwait-for 30000 /collab/presence/follow/inSync == true\nsettle\n\
             wait-for 5000 /statusById/status.collab.follow == \"Following Sam\"\ndump-state {}\n\
             key down\nwait-for 5000 /collab/presence/follow == null\nwait-for 5000 /statusById/status.collab.follow == null\n{}\
             cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /active/readOnly == null\nkey ctrl+end\ntype mine\n\
             cmd ferrum.collab.followToSide {{\"participant\": 0}}\nwait-for 10000 /collab/presence/follow/side == true\n{}\
             wait-for 30000 /editorGroups/1/tabs contains \"main.rs\"\nwait-for 30000 /collab/presence/follow/inSync == true\nsettle\ndump-state {}\n{}{}\
             type more\nwait-for 30000 /editorGroups/1/tabs contains \"long.rs\"\nwait-for 30000 /collab/presence/follow/inSync == true\nsettle\ndump-state {}\n{}\
             cmd ferrum.collab.stopFollowing\nwait-for 5000 /collab/presence/follow == null\n\
             wait-for 30000 /notifications contains \"Sam requested you to follow them.\"\nwait-for 10000 /collab/presence/follow/id == 0\nwait-for 10000 /collab/presence/follow/side == false\n{}\
             cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestJoined"),
            wait_mark("hostAt200"),
            d("guest-followed.json").display(),
            mark("guestStopped"),
            wait_mark("hostAtMain"),
            d("guest-side1.json").display(),
            mark("sideSeen"),
            wait_mark("hostAt40"),
            d("guest-side2.json").display(),
            mark("sideDone"),
            mark("guestFocused"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let h200 = read_json(&d("host-at-200.json"));
    let gf = read_json(&d("guest-followed.json"));
    let top = h200["collab"]["presence"]["mine"]["topLine"].as_u64().unwrap();
    assert!(top > 100, "the host scrolled: top line {top}");
    assert_eq!(gf["collab"]["presence"]["mine"]["topLine"].as_u64(), Some(top), "the follower's top line is the host's");
    assert_eq!(gf["collab"]["presence"]["follow"]["side"], false);
    assert!(gf["active"]["path"].as_str().unwrap().ends_with("long.rs"));
    let tab = gf["editorGroups"][0]["tabs"].as_array().unwrap().iter().find(|t| t["active"] == true).unwrap().clone();
    assert_eq!(tab["preview"], true, "followed files open as preview tabs: {tab}");
    // Follow to the side: the user's group (0) is untouched by the side group's moves.
    let s1 = read_json(&d("guest-side1.json"));
    let s2 = read_json(&d("guest-side2.json"));
    for s in [&s1, &s2] {
        assert_eq!(s["groups"], 2, "a side group");
        assert_eq!(s["editorGroups"][0]["active"], true, "the user's group keeps focus");
        assert_eq!(s["focus"], "editor");
        assert!(s["active"]["path"].as_str().unwrap().ends_with("notes.txt"));
    }
    assert_eq!(s1["active"]["scrollTop"], s2["active"]["scrollTop"]);
    assert_eq!(s1["editorGroups"][0]["tabs"].as_array().unwrap().len(), s2["editorGroups"][0]["tabs"].as_array().unwrap().len());
    let text2 = s2["active"]["text"].as_str().unwrap();
    assert!(text2.contains("minemore"), "typing in the user's group went to its own document: {text2}");
    // The caret the user put there stays (after "minemore").
    let c2 = &s2["active"]["cursors"][0];
    let lines: Vec<&str> = text2.split('\n').collect();
    let at = lines[c2["line"].as_u64().unwrap() as usize - 1];
    assert!(at.ends_with("minemore") && c2["col"].as_u64().unwrap() as usize == at.chars().count() + 1, "{c2} in {at:?}");
    let side_tabs = |s: &Value| s["editorGroups"][1]["tabs"].as_array().unwrap().iter().filter(|t| t["active"] == true).map(|t| t["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(side_tabs(&s1), ["main.rs"]);
    assert_eq!(side_tabs(&s2), ["long.rs"]);
}

/// An agent turn on the host makes the agent a

/// participant ("agent of Sam") that guests see in the roster and can follow.
#[test]
fn agent_presence_in_session() {
    let e = env();
    let d = |n: &str| e.root.join(n);
    // The host has notes.txt open (the agent writes through the buffers) and works in main.rs.
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 10000 /active/text contains \"a needle\"\ncmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 10000 /active/text contains \"needle one\"\n\
             {}cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/fake == \"ready\"\n\
             cmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 120000 /agent/conns/0/turns/0/running == false\n\
             wait-for 30000 /collab/agents contains \"Fake Agent\"\ndump-state {}\n{}{GUEST_GONE}",
            p(&e.ws.join("notes.txt")),
            p(&e.ws.join("src/main.rs")),
            wait_mark("guestJoined"),
            d("host-agent.json").display(),
            wait_mark("guestFollowedAgent"),
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}{}wait-for 120000 /collab/participants contains \"Fake Agent\"\n\
             cmd ferrum.collab.follow {{\"name\": \"Fake Agent\"}}\nwait-for 10000 /collab/presence/follow/name == \"Fake Agent\"\n\
             wait-for 60000 /active/path contains \"notes.txt\"\nwait-for 60000 /active/text contains \"agent was here\"\nsettle\ndump-state {}\n{}\
             cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestJoined"),
            d("guest-agent.json").display(),
            mark("guestFollowedAgent"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let hs = read_json(&d("host-agent.json"));
    let gs = read_json(&d("guest-agent.json"));
    let agent = |s: &Value, list: &str| s["collab"][list].as_array().unwrap().iter().find(|p| p["agent"] == true).cloned().unwrap_or_else(|| panic!("no agent: {}", s["collab"][list]));
    let ha = agent(&hs, "agents");
    let ga = agent(&gs, "participants");
    assert_eq!(hs["collab"]["participants"].as_array().unwrap().len(), 2, "the host's people: Sam and Guest");
    assert_eq!(ha["name"], "Fake Agent");
    assert_eq!(ga["name"], "Fake Agent");
    assert_eq!(ga["id"], ha["id"]);
    assert_eq!(ga["color"], 3, "agents take participant 4 (Brass) when free");
    assert_eq!(ga["owner"], 0, "the agent of the host");
    let r = remote_of(&gs, ga["id"].as_u64().unwrap());
    assert_eq!(r["path"], "/proj/notes.txt", "the guest sees where the agent is");
}

/// Screenshots of following (`FERRUM_COLLAB_SHOTS=<dir>`, ignored like `screenshots`): the guest


/// following the host (follow bar, outline, the host's caret and name flag, tab dots, the
/// avatar stack, the status item), the guest's Session view with Follow buttons, Follow to
/// the Side, and the host with the guest's caret.
#[test]
#[ignore]
fn follow_screenshots() {
    let Some(dir) = std::env::var_os("FERRUM_COLLAB_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let dir = ferrum_platform::paths::canonicalize(&dir).unwrap();
    let e = env();
    let long = long_file(&e);
    let shot = |n: &str| format!("shot {}\n", dir.join(n).display());
    let mut h = host_with(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{long}\", \"line\": 60}}\nwait-for 10000 /active/text contains \"line 060\"\nkey shift+end\n{}{}\
             key down\nkey down\nkey end\nsettle\n{}{}cmd notifications.clearAll\ncmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 10000 /active/text contains \"a needle\"\n\
             wait-for 30000 /collab/presence/remote/0/flag == true\nsettle\n{}cmd workbench.test.open {{\"path\": \"{long}\", \"line\": 60}}\nsettle\n{}{GUEST_GONE}",
            mark("hostAt60"),
            wait_mark("guestShot1"),
            mark("hostMoved"),
            wait_mark("guestInNotes"),
            p(&e.ws.join("notes.txt")),
            shot("m6-host-guest-caret.png"),
            mark("hostShot"),
        ),
        Some(&dir.join("m6-host-final.png")),
    );
    let l = link(&e, &mut h);
    let g = guest_with(
        &e,
        &l,
        &format!(
            "{JOINED}{}wait-for 30000 /active/path contains \"long.rs\"\nwait-for 30000 /collab/presence/follow/inSync == true\ncmd notifications.clearAll\n\
             wait-for 10000 /collab/presence/remote/0/flag == true\nsettle\n{}{}{}wait-for 10000 /collab/presence/remote/0/flag == true\nsettle\n{}\
             cmd ferrum.collab.showParticipants\nsettle\n{}\
             cmd ferrum.collab.stopFollowing\ncmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /active/readOnly == null\nkey ctrl+end\ntype hello\n{}{}\
             cmd ferrum.collab.followToSide {{\"participant\": 0}}\nwait-for 30000 /editorGroups/1/tabs contains \"long.rs\"\nwait-for 30000 /collab/presence/follow/inSync == true\nsettle\n{}\
             cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            wait_mark("hostAt60"),
            shot("m6-guest-following.png"),
            mark("guestShot1"),
            wait_mark("hostMoved"),
            shot("m6-guest-flag-moved.png"),
            shot("m6-guest-participants.png"),
            mark("guestInNotes"),
            wait_mark("hostShot"),
            shot("m6-guest-follow-side.png"),
        ),
        Some(&dir.join("m6-guest-final.png")),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
}

/// With both carets on screen and the guest following the

/// host, nothing is sent, nothing wakes and nothing repaints while nobody does anything; the
/// name-flag timer is not armed when idle.
#[test]
fn presence_idle_energy() {
    let e = env();
    let probe = |name: &str| format!("dump-state {}\n", e.root.join(name).display());
    let notes = p(&e.ws.join("notes.txt"));
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 30000 /collab/docs/0/guests >= 1\nkey ctrl+end\n{}{}\
             cmd notifications.clearAll\nsettle\nwait-for 10000 /collab/presence/flagTimer == false\nwait 500\n{}wait 4000\n{}{}{GUEST_GONE}",
            mark("hostReady"),
            wait_mark("guestIdle"),
            probe("h0.json"),
            probe("h1.json"),
            mark("hostIdleDone"),
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}{}wait-for 20000 /active/text contains \"a needle\"\nwait-for 20000 /collab/presence/follow/inSync == true\nwait-for 10000 /collab/presence/remote/0/sels != []\n\
             cmd notifications.clearAll\nsettle\nwait-for 10000 /collab/presence/flagTimer == false\nwait 500\n{}wait 300\n\
             {}wait 4000\n{}{}cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            wait_mark("hostReady"),
            mark("guestIdle"),
            probe("g0.json"),
            probe("g1.json"),
            wait_mark("hostIdleDone"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let read = |n: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(e.root.join(n)).unwrap()).unwrap() };
    for (who, a, b) in [("host", read("h0.json"), read("h1.json")), ("guest", read("g0.json"), read("g1.json"))] {
        print_idle_changes(who, &a, &b);
        assert_eq!(a["wakes"], b["wakes"], "{who}: wakes while idle");
        assert_eq!(a["redraws"], b["redraws"], "{who}: redraws while idle");
        assert_eq!(a["collab"]["linkBytes"], b["collab"]["linkBytes"], "{who}: link bytes while idle");
        assert_eq!(a["collab"]["presence"]["sent"], b["collab"]["presence"]["sent"], "{who}: presence sent while idle");
        assert_eq!(b["collab"]["presence"]["flagTimer"], false, "{who}: the flag timer is not armed while idle");
    }
    let g1 = read("g1.json");
    assert_eq!(g1["collab"]["presence"]["follow"]["id"], 0, "the guest still follows the host");
    assert!(!sels(&remote_of(&g1, 0)["sels"]).is_empty(), "the host's caret is on the guest's screen");
}

// ------------------------------------------------------------------------------------ remote hosts

/// `rejoin_within_and_after_window`: the host drops the guest's link

/// (`ferrum.collab.test.dropGuest`); the guest's banner offers Rejoin; within the window its
/// resume token admits it again WITHOUT a join card, as the same participant, and its
/// document resumes without a snapshot (no reset) and stays editable. Dropped again and
/// rejoining after the window (lowered to 1.5 s by `FERRUM_TEST_COLLAB_RESUME_MS`), the


/// host is asked again; the guest comes back as a new participant and its document is
/// reloaded from the host.
#[test]
fn rejoin_within_and_after_window() {
    rejoin_within_and_after_window_on(HostKind::Local);
}

fn rejoin_within_and_after_window_on(kind: HostKind) {
    let e = env_on(kind);
    let notes = p(&e.ws.join("notes.txt"));
    let mid = e.root.join("host-mid.json");
    let mut h = host_env(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 10000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n\
             {}wait-for 20000 /active/text contains \"BEFORE\"\n\
             cmd ferrum.collab.test.dropGuest {{\"participant\": 1}}\nwait-for 30000 /collab/events/disconnected >= 1\n\
             wait-for 60000 /collab/events/rejoined >= 1\nwait-for 5000 /notifications contains \"Guest rejoined the collaboration session.\"\n\
             wait-for 30000 /active/text contains \"AFTER\"\ndump-state {}\n{}\
             cmd ferrum.collab.test.dropGuest {{\"participant\": 1}}\nwait-for 30000 /collab/events/disconnected >= 2\n\
             wait-for 60000 /collab/pending/0/name == \"Guest\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\n{GUEST_GONE}",
            wait_mark("guestTyped"),
            mid.display(),
            mark("hostSawAfter"),
        ),
        None,
        &[("FERRUM_TEST_COLLAB_RESUME_MS", "1500")],
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nkey ctrl+end\ntype BEFORE\n{}\
             wait-for 30000 /collab/phase == \"disconnected\"\nwait-for 5000 /notifications contains \"Disconnected from the collaboration session.\"\n\
             cmd ferrum.collab.rejoin\nwait-for 30000 /collab/phase == \"connected\"\nwait-for 20000 /collab/docs/0/phase == \"Live\"\nwait-for 10000 /active/readOnly == null\n\
             key ctrl+end\ntype AFTER\ndump-state {}\n{}\
             wait-for 30000 /collab/phase == \"disconnected\"\nwait 2500\ncmd ferrum.collab.rejoin\nwait 500\n\
             wait-for 60000 /collab/phase == \"connected\"\nwait-for 30000 /collab/you == 2\nwait-for 30000 /collab/docs/0/phase == \"Live\"\n\
             wait-for 20000 /active/text contains \"BEFOREAFTER\"\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestTyped"),
            e.root.join("guest-mid.json").display(),
            wait_mark("hostSawAfter"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let hm = read_json(&mid);
    assert_eq!(hm["collab"]["events"]["joined"], 1, "the rejoin is not a new join: {}", hm["collab"]["events"]);
    assert_eq!(hm["collab"]["events"]["rejoined"], 1);
    assert_eq!(hm["collab"]["participants"][1]["id"], 1, "the same participant");
    assert_eq!(hm["collab"]["participants"][1]["name"], "Guest");
    let gm = read_json(&e.root.join("guest-mid.json"));
    assert_eq!(gm["collab"]["you"], 1);
    assert_eq!(gm["collab"]["docs"][0]["resets"], 0, "resumed without a snapshot: {}", gm["collab"]["docs"]);
    assert_eq!(hr.state["collab"]["events"]["joined"], 2, "after the window: a new approval");
}

/// A participant the host removed while it was disconnected presents its token:

/// `Rejected { removed }`, no join card, and the guest is told.
#[test]
fn removed_participant_token_refused() {
    let e = env();
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}{}cmd ferrum.collab.test.dropGuest {{\"participant\": 1}}\nwait-for 30000 /collab/events/disconnected >= 1\n\
             cmd ferrum.collab.remove {{\"participant\": 1}}\nwait-for 5000 /collab/departed == []\n{}\
             {}assert-state /collab/pending []\nassert-state /collab/events/rejoined 0\n",
            wait_mark("guestJoined"),
            mark("removed"),
            wait_mark("guestRefused"),
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}{}wait-for 30000 /collab/phase == \"disconnected\"\n{}cmd ferrum.collab.rejoin\n\
             wait-for 30000 /collab/phase == \"failed\"\nwait-for 5000 /notifications contains \"The host removed you from the collaboration session.\"\n{}",
            mark("guestJoined"),
            wait_mark("removed"),
            mark("guestRefused"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    assert_eq!(hr.state["collab"]["events"]["joined"], 1);
}

/// The fake `ssh` (`tests/remote_fakes`) first on a process's PATH: its log, the "remote
/// user's" home and the TCP pipe it runs for `-W` / `-R` (`ferrum-fake-netcat`).
struct Fakes {
    bin: PathBuf,
    log: PathBuf,
    home: PathBuf,
}

fn fakes(e: &Env) -> Fakes {
    let bin = remote_fakes::install(&e.root.join("fakebin"));
    let home = e.root.join("fake-remote-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(e.root.join("run")).unwrap();
    Fakes { bin, log: e.root.join("remote.log"), home }
}

impl Fakes {
    fn envs(&self, e: &Env) -> Vec<(String, String)> {
        vec![
            ("PATH".into(), format!("{}:/usr/bin:/bin", self.bin.display())),
            ("FAKE_NETCAT".into(), env!("CARGO_BIN_EXE_ferrum-fake-netcat").into()),
            ("FAKE_REMOTE_HOME".into(), p(&self.home)),
            ("FAKE_REMOTE_LOG".into(), p(&self.log)),
            ("XDG_RUNTIME_DIR".into(), p(&e.root.join("run"))),
        ]
    }
}

fn as_refs(v: &[(String, String)]) -> Vec<(&str, &str)> {
    v.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect()
}

/// Merge `extra` into the host's user settings.
fn host_settings(e: &Env, extra: Value) {
    let f = e.host_cfg.join("settings.json");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    std::fs::write(f, v.to_string()).unwrap();
}

/// A link file another command wrote (`copyLinkSsh {"linkFile": ..}`).
fn link_at(f: &Path, h: &mut Proc) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(l) = std::fs::read_to_string(f)
            && l.ends_with('\n')
        {
            return l.trim().to_string();
        }
        assert!(h.running() && Instant::now() < deadline, "no link at {}\n{}", f.display(), tail(&std::fs::read_to_string(&h.err).unwrap_or_default()));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `join_through_fake_ssh`: the host listens on loopback only; the guest

/// runs *Join Collaboration Session through SSH...* with the destination `devbox`. The first
/// (batch) ssh needs a password, so the sign-in runs in the guest's integrated terminal
/// (the password typed there, never on a command line); then `ssh -W 127.0.0.1:<port> --
/// devbox` through the control master is the stream, and the session works as over TCP.
#[test]
fn join_through_fake_ssh() {
    let e = env();
    host_settings(&e, json!({"ferrum.collab.listen": "loopback"}));
    let f = fakes(&e);
    let notes = p(&e.ws.join("notes.txt"));
    let mut h = host(
        &e,
        &format!("{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 30000 /collab/docs/0/guests >= 1\nwait-for 30000 /active/text contains \"OVERSSH\"\n{GUEST_GONE}"),
    );
    let l = link(&e, &mut h);
    assert!(!l.contains("ssh="), "{l}");
    let port = ferrum_collab::invite::Invite::parse(&l).unwrap().port;
    let marker = e.root.join("signed-in");
    let mut envs = f.envs(&e);
    envs.push(("FAKE_SSH_NEED_SIGNIN".into(), p(&marker)));
    let g = ferrum(
        &e,
        &e.guest_cfg,
        "guest-home",
        &format!(
            "cmd ferrum.collab.joinSsh {{\"link\": {}, \"destination\": \"devbox\"}}\nwait-for 30000 /remote/state == \"signingIn\"\nwait-for 10000 /notifications contains \"ssh needs you\"\n\
             wait-term 10000 password:\ntype secret\\n\n\
             {JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\nkey ctrl+end\ntype OVERSSH\n\
             wait 1000\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            js(&l)
        ),
        &[],
        None,
        &as_refs(&envs),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    assert!(marker.exists(), "the sign-in ran");
    let lines = remote_fakes::log_lines(&f.log);
    let interactive: Vec<&String> = lines.iter().filter(|x| !x.contains("[BatchMode=yes]")).collect();
    assert_eq!(interactive.len(), 1, "exactly one interactive ssh (the terminal's): {lines:#?}");
    assert!(interactive[0].contains("[ControlMaster=auto]") && interactive[0].contains("[--] [devbox]"), "{}", interactive[0]);
    let w = format!("[-W] [127.0.0.1:{port}] [--] [devbox]");
    let tunnels: Vec<&String> = lines.iter().filter(|x| x.contains(&w)).collect();
    assert_eq!(tunnels.len(), 2, "the batch attempt that needed the user, then the stream: {lines:#?}");
    assert!(tunnels.iter().all(|x| x.contains("[BatchMode=yes]") && x.contains("[ControlMaster=no]") && x.ends_with("[--] [devbox]")), "{tunnels:#?}");
    assert!(!lines.iter().any(|x| x.contains("secret")), "no password on a command line: {lines:#?}");
    // The host saw a guest from its loopback (the far end of ssh's forward).
    assert_eq!(hr.state["collab"]["onlyLoopback"], true);
}

/// The `-R` meeting point. The host invites through ssh to `devbox`, answers that

/// it is another machine, and runs `ssh -N -R 127.0.0.1:0:127.0.0.1:<port> -- devbox`; the
/// link names the port the fake server allocated, the guest joins through `ssh -W` to that
/// port (the fake forwards to the host's listener), and ending the session ends that ssh.
#[test]
fn join_through_ssh_meeting_point() {
    let e = env();
    host_settings(&e, json!({"ferrum.collab.listen": "loopback", "ferrum.collab.sshDestination": "devbox"}));
    let f = fakes(&e);
    let ssh_file = e.root.join("ssh-link.txt");
    let mid = e.root.join("host-forward.json");
    let fenvs = f.envs(&e);
    let mut h = host_env(
        &e,
        &format!(
            "cmd ferrum.collab.copyLinkSsh {{\"thisMachine\": false, \"linkFile\": {}}}\nwait-for 30000 /collab/sshLink != null\ndump-state {}\n\
             {ACCEPT}{GUEST_GONE}cmd ferrum.collab.end\nwait-for 10000 /collab/role == \"none\"\nwait 500\n",
            js(&p(&ssh_file)),
            mid.display()
        ),
        None,
        &as_refs(&fenvs),
    );
    let plain = link(&e, &mut h);
    let l = link_at(&ssh_file, &mut h);
    let host_port = ferrum_collab::invite::Invite::parse(&plain).unwrap().port;
    let inv = ferrum_collab::invite::Invite::parse(&l).unwrap();
    assert_eq!(inv.ssh.as_deref(), Some("devbox"), "{l}");
    assert_ne!(inv.port, host_port, "the server's allocated port");
    let g = ferrum(
        &e,
        &e.guest_cfg,
        "guest-home",
        &format!("{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\""),
        &["--join".into(), l.clone()],
        None,
        &as_refs(&fenvs),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let lines = remote_fakes::log_lines(&f.log);
    let r = format!("[-N] [-R] [127.0.0.1:0:127.0.0.1:{host_port}] [--] [devbox]");
    assert!(lines.iter().any(|x| x.contains(&r) && x.contains("[BatchMode=yes]") && x.contains("[ExitOnForwardFailure=yes]")), "{lines:#?}");
    assert!(lines.iter().any(|x| x.contains(&format!("[-W] [127.0.0.1:{}] [--] [devbox]", inv.port))), "{lines:#?}");
    let pid = read_json(&mid)["collab"]["forward"]["pid"].as_u64().expect("the meeting point's pid");
    let st = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    assert!(st.is_empty() || st.contains("State:\tZ"), "the meeting point's ssh ended with the session: {st}");
}

// ---------------------------------------------------- a remote window hosts

/// The host's window is a remote (`kind`); it shares its folder. The guest's

/// explorer, Ctrl+P and search are relayed to the host window's server (jail on the server's
/// paths: no `.env`, no `.git`); the shared document is the host's remote document: the
/// host's typing reaches the guest, the guest's reaches the host, and the guest's Ctrl+S is
/// the host's two-phase save through its server (the file on disk has the text).
fn share_remote_folder(kind: HostKind) {
    let e = env_on(kind);
    let notes = p(&e.ws.join("notes.txt"));
    let hmid = e.root.join("host-mid.json");
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n\
             key ctrl+end\ntype HOSTTYPED\nwait-for 30000 /active/text contains \"GUESTTYPED\"\nwait-for 30000 /active/dirty == false\ndump-state {}\n{}{GUEST_GONE}",
            hmid.display(),
            mark("hostSaved"),
        ),
    );
    let l = link(&e, &mut h);
    let gmid = e.root.join("guest-mid.json");
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.action.quickOpen\ntype notes\nwait-for 20000 /quickInput/items contains \"notes.txt\"\nkey enter\n\
             wait-for 20000 /active/text contains \"a needle\"\nwait-for 30000 /active/text contains \"HOSTTYPED\"\nwait-for 20000 /active/readOnly == null\n\
             key ctrl+end\ntype GUESTTYPED\nwait-for 10000 /active/dirty == true\nkey ctrl+s\n{}wait-for 20000 /active/dirty == false\n\
             key ctrl+shift+f\ntype needle\nwait-state 20000 /sidebarViews/1/state/status \"done\"\ndump-state {}\n\
             cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            wait_mark("hostSaved"),
            gmid.display(),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let hm = read_json(&hmid);
    assert_eq!(hm["collab"]["relay"]["root"], p(&e.ws), "{kind:?}: the host relays its remote folder: {}", hm["collab"]["relay"]);
    assert_eq!(hm["collab"]["relay"]["connected"], true);
    let mid = read_json(&gmid);
    let rows = mid["remote"]["tree"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert!(rows.contains(&"notes.txt".into()) && rows.contains(&"src/".into()), "{kind:?}: {rows:?}");
    assert!(!rows.iter().any(|r| r.contains(".env") || r.contains(".git")), "{kind:?}: {rows:?}");
    let search = mid["sidebarViews"][1]["state"].to_string();
    assert!(search.contains("notes.txt") && search.contains("main.rs"), "{kind:?}: {search}");
    assert!(!search.contains(".env") && !search.contains("needle-secret") && !search.contains(&p(&e.root)), "{kind:?}: {search}");
    let on_disk = std::fs::read_to_string(e.ws.join("notes.txt")).unwrap();
    assert!(on_disk.contains("HOSTTYPED") && on_disk.contains("GUESTTYPED"), "{kind:?}: saved through the host's server: {on_disk:?}");
    assert!(!mid.to_string().contains(&p(&e.ws)), "{kind:?}: no server path reached the guest");
}

#[test]
fn remote_host_shares_its_folder() {
    share_remote_folder(HostKind::Test);
}

#[test]
fn ssh_host_shares_its_folder() {
    share_remote_folder(HostKind::Ssh);
}

#[test]
fn container_host_shares_its_folder() {
    share_remote_folder(HostKind::Container);
}

/// The browsing and editing scenarios with the host in a remote window: hostile paths against the relay
/// (links out of the folder resolved by the server), the guest's save (and the host's
/// failure text for a read-only file) through the server, concurrent typing, rejoin.
#[test]
fn remote_host_excluded_and_escaping_paths() {
    excluded_and_escaping_paths_on(HostKind::Test);
}

#[test]
fn ssh_host_excluded_and_escaping_paths() {
    excluded_and_escaping_paths_on(HostKind::Ssh);
}

#[test]
fn remote_host_guest_save_writes_on_host() {
    guest_save_writes_on_host_on(HostKind::Test);
}

#[test]
fn container_host_guest_save_writes_on_host() {
    guest_save_writes_on_host_on(HostKind::Container);
}

#[test]
fn remote_host_concurrent_typing_converges() {
    concurrent_typing_converges_on(HostKind::Test);
}

#[test]
fn remote_host_rejoin_within_and_after_window() {
    rejoin_within_and_after_window_on(HostKind::Test);
}

/// The host's remote is killed mid-session. The guest's search answers "The host

/// is not connected to WSL: Ubuntu." while the shared document keeps working (it lives in
/// the host's process); after the host reconnects, the guest's search runs again.
#[test]
fn host_remote_killed_mid_session() {
    let e = env_on(HostKind::Test);
    let notes = p(&e.ws.join("notes.txt"));
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n{}\
             cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\nkey ctrl+end\ntype WHILEDOWN\nsettle\nwait 300\nwait-for 10000 /collab/relay/connected == false\n{}{}\
             click-toast Reconnect\nwait-for 30000 /remote/state == \"connected\"\nwait-for 10000 /collab/relay/connected == true\n{}{}{GUEST_GONE}",
            wait_mark("guestOpened"),
            mark("hostDown"),
            wait_mark("guestSawDown"),
            mark("hostBack"),
            wait_mark("guestSearchedAgain"),
        ),
    );
    let l = link(&e, &mut h);
    let down = e.root.join("guest-down.json");
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\n{}{}\
             wait-for 30000 /active/text contains \"WHILEDOWN\"\nkey ctrl+shift+f\ntype needle\nwait-for 20000 /sidebarViews/1/state/summary contains \"not connected\"\ndump-state {}\n{}{}\
             key escape\ncmd workbench.action.findInFiles\nkey ctrl+a\ntype needle2\nkey ctrl+a\ntype needle\nwait-state 30000 /sidebarViews/1/state/status \"done\"\ndump-state {}\n{}\
             cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestOpened"),
            wait_mark("hostDown"),
            down.display(),
            mark("guestSawDown"),
            wait_mark("hostBack"),
            e.root.join("guest-again.json").display(),
            mark("guestSearchedAgain"),
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let again = read_json(&e.root.join("guest-again.json"))["sidebarViews"][1]["state"].to_string();
    assert!(again.contains("main.rs"), "the search runs again after the host reconnected: {again}");
    let d = read_json(&down);
    let search = d["sidebarViews"][1]["state"].to_string();
    assert!(search.contains("The host is not connected to WSL: Ubuntu."), "{search}");
    assert!(d["active"]["text"].as_str().unwrap().contains("WHILEDOWN"), "the shared document kept working");
}

/// The `ferrum://` URL handler: `ferrum --open-url <link>` (what the installers

/// register) opens the join prompt prefilled with the link and joins nothing by itself: the
/// host sees no request until the user presses Enter. A command line with an injected
/// argument after the URL is ignored whole (the window says so and joins nothing).
#[test]
fn url_handler_shows_the_join_prompt_first() {
    let e = env();
    let mut h = host(&e, &format!("{}assert-state /collab/pending []\n{}wait-for 30000 /collab/pending/0/name == \"Guest\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/events/joined >= 1\n{GUEST_GONE}", wait_mark("prompted"), mark("checked")));
    let l = link(&e, &mut h);
    let g = ferrum(
        &e,
        &e.guest_cfg,
        "guest-home",
        &format!(
            "wait-for 60000 /quickInput/message == \"Enter the collaboration session link\"\nassert-state /quickInput/text \"<redacted>\"\nwait 500\nassert-state /collab/role \"none\"\n{}{}key enter\n{JOINED}cmd ferrum.collab.leave\nwait-for 30000 /collab/role == \"none\"",
            mark("prompted"),
            wait_mark("checked"),
        ),
        &["--open-url".into(), l.clone()],
        None,
        &[],
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    assert!(!gr.err.contains("k="), "the link never reaches the log");
    // A command line with an argument after the URL (text that broke out of the registered
    // command's quotes) drops every argument, `--script` included, so it is covered by the
    // unit tests of `collab::url` rather than here (it would open a real window).
}

/// A guest that said `Leave` cannot come back with its resume token.

/// Otherwise a read-only guest could leave and resume at once: admitted without a join card,
/// read-write (the session's default) and under the new request's name. The host is
/// asked again (a card under the new name), and the host's answer decides.
#[test]
fn leave_then_resume_needs_a_new_approval() {
    let e = env();
    let mut h = host(
        &e,
        "wait-for 30000 /collab/pending/0/name == \"Mallory\"\ncmd ferrum.collab.accept {\"readOnly\": true}\nwait-for 30000 /collab/participants >= 2\n\
         wait-for 30000 /collab/participants <= 1\nwait-for 30000 /collab/pending/0/name == \"Host\"\ncmd ferrum.collab.reject\nwait-for 10000 /collab/events/rejected >= 1\n\
         assert-state /collab/events/rejoined 0\nwait 300\n",
    );
    let l = link(&e, &mut h);
    let raw = raw_join(&l, "Mallory");
    let token = raw.resume;
    raw.link.send_blocking(RAW_SESSION, &ferrum_remote_proto::msg::Leave {}.into());
    std::thread::sleep(Duration::from_millis(300));
    raw.link.close("left");
    drop(raw);
    let again = raw_dial(&l, "Host", Some(token));
    let hr = h.finish();
    check(&hr, "host");
    let err = again.expect_err("a guest that left must not be admitted again without the host");
    assert!(err.contains("did not accept"), "{err}");
}

/// A guest repeating Focus Participants cannot take the host's view:

/// the host acts on one request every 5 s per guest, so its Stop Following holds while the
/// guest keeps asking.
#[test]
fn focus_requests_are_rate_limited() {
    let e = env();
    let mut h = host(
        &e,
        &format!(
            "wait-for 30000 /collab/pending/0/name == \"Pushy\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\n\
             wait-for 30000 /collab/presence/follow != null\ncmd ferrum.collab.stopFollowing\nwait 1500\nassert-state /collab/presence/follow null\n{}wait-for 30000 /collab/participants <= 1\n",
            mark("checked")
        ),
    );
    let l = link(&e, &mut h);
    let raw = raw_join(&l, "Pushy");
    let t = Instant::now();
    while !e.root.join("marks/checked").exists() {
        assert!(h.running() && t.elapsed() < Duration::from_secs(60), "{}", tail(&std::fs::read_to_string(&h.err).unwrap_or_default()));
        raw.link.send(RAW_SESSION, &ferrum_remote_proto::msg::FocusRequest {}.into());
        std::thread::sleep(Duration::from_millis(20));
    }
    raw.link.close("done");
    drop(raw);
    let hr = h.finish();
    check(&hr, "host");
}

/// A destination only the link names (`ssh=`) never gets an

/// interactive sign-in by itself: the guest is asked first ("Sign in only if you expected
/// this host"), and the sign-in forwards nothing (no agent, no X11, no forwardings).
#[test]
fn a_links_ssh_destination_asks_before_signing_in() {
    ssh_guest_signs_in(false);
}

/// The same guest with Remote development switched off (Collaboration on): the sign-in
/// (`host::connect::start_sign_in`) and its end (`task_exited`) are the guest's, and the
/// Remote switch must not refuse them. Deleting the guest clause of `host::refused_off`
/// makes this fail.
#[test]
fn a_guest_signs_in_through_ssh_with_remote_off() {
    ssh_guest_signs_in(true);
}

fn ssh_guest_signs_in(remote_off: bool) {
    let e = env();
    if remote_off {
        std::fs::write(e.guest_cfg.join("settings.json"), json!({"ferrum.collab.userName": "Guest", "ferrum.features.remote": false}).to_string()).unwrap();
    }
    host_settings(&e, json!({"ferrum.collab.listen": "loopback"}));
    let f = fakes(&e);
    let mut h = host(&e, &format!("{ACCEPT}{GUEST_GONE}"));
    let l = format!("{}&ssh=devbox", link(&e, &mut h));
    let marker = e.root.join("signed-in");
    let mut envs = f.envs(&e);
    envs.push(("FAKE_SSH_NEED_SIGNIN".into(), p(&marker)));
    let g = ferrum(
        &e,
        &e.guest_cfg,
        "guest-home",
        &format!(
            "cmd ferrum.collab.join {{\"link\": {}}}\nwait-for 30000 /notifications contains \"Sign in only if you expected this host\"\nwait 500\n\
             cmd ferrum.collab.test.mark {{\"asked\": true}}\ncmd ferrum.collab.sshSignIn\nwait-for 30000 /remote/state == \"signingIn\"\n\
             wait-term 10000 password:\ntype secret\\n\n{JOINED}cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            js(&l)
        ),
        &[],
        None,
        &as_refs(&envs),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let lines = remote_fakes::log_lines(&f.log);
    let interactive: Vec<&String> = lines.iter().filter(|x| !x.contains("[BatchMode=yes]")).collect();
    assert_eq!(interactive.len(), 1, "one interactive ssh, after the user agreed: {lines:#?}");
    for o in ["[ForwardAgent=no]", "[ForwardX11=no]", "[ClearAllForwardings=yes]"] {
        assert!(interactive[0].contains(o), "{o}: {}", interactive[0]);
    }
    assert!(lines.iter().filter(|x| x.contains("[-W]")).all(|x| x.contains("[ForwardAgent=no]") && x.contains("[ForwardX11=no]")), "{lines:#?}");
    if remote_off {
        assert_eq!(gr.state["features"]["remote"]["on"], false, "the guest ran with Remote off");
    }
}

/// ("8 invalid collaboration messages from one guest: disconnect"; the


/// left the counting to the app): a raw guest that sends host-to-guest messages on its
/// collaboration channels is disconnected at the eighth ("protocol error"), and its resume
/// token is revoked: coming back needs a new approval.
#[test]
fn eight_invalid_messages_disconnect() {
    let e = env();
    let mut h = host(
        &e,
        "wait-for 30000 /collab/pending/0/name == \"Noisy\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\n\
         wait-for 30000 /collab/participants <= 1\nwait-for 30000 /collab/pending/0/name == \"Noisy\"\ncmd ferrum.collab.reject\nwait-for 10000 /collab/events/rejected >= 1\nassert-state /collab/events/rejoined 0\nwait 300\n",
    );
    let l = link(&e, &mut h);
    let raw = raw_join(&l, "Noisy");
    let token = raw.resume;
    use ferrum_remote_proto::msg as m;
    for i in 0..7u64 {
        raw.link.send_blocking(RAW_DOCS, &m::DocSaveDone { id: i, ok: true, message: String::new() }.into());
    }
    std::thread::sleep(Duration::from_millis(500));
    assert!(!raw.link.is_closed(), "seven are tolerated");
    raw.link.send_blocking(RAW_SESSION, &m::Roster { you: 1, host_name: "x".into(), folder_name: "x".into(), read_only_session: false, participants: vec![] }.into());
    let t = Instant::now();
    while !raw.link.is_closed() {
        assert!(t.elapsed() < Duration::from_secs(20), "not disconnected at the eighth");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(raw);
    let again = raw_dial(&l, "Noisy", Some(token));
    let hr = h.finish();
    check(&hr, "host");
    assert!(hr.err.contains("protocol error") || hr.err.contains("8 of 8"), "{}", tail(&hr.err));
    assert!(again.err().is_some_and(|e| e.contains("did not accept")), "the token was revoked: the host was asked again");
}

/// With the host's

/// window on a remote, a file created in the shared folder on the server appears in the
/// guest's explorer (the relayed watcher), and an excluded one does not.
#[test]
fn remote_host_relays_watcher_events() {
    let e = env_on(HostKind::Test);
    let mut h = host(&e, &format!("wait-for 30000 /collab/pending/0/name == \"Guest\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/events/joined >= 1\n{GUEST_GONE}"));
    let l = link(&e, &mut h);
    let mut g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}{}wait-for 30000 /remote/tree contains \"fresh-on-server.txt\"\nassert-state /collab/role \"guest\"\ndump-state {}\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestJoined"),
            e.root.join("g-watch.json").display()
        ),
    );
    await_mark(&e, "guestJoined", &mut [&mut h, &mut g]);
    std::fs::write(e.ws.join(".env.fresh"), "SECRET=1\n").unwrap();
    std::fs::write(e.ws.join("fresh-on-server.txt"), "new\n").unwrap();
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let rows = read_json(&e.root.join("g-watch.json"))["remote"]["tree"].to_string();
    assert!(!rows.contains(".env.fresh"), "{rows}");
}

/// An agent turn on a host whose window is a remote

/// edits the shared document through the host's buffers, and the guest sees it live.
#[test]
fn remote_host_agent_turn_reaches_the_guest() {
    let e = env_on(HostKind::Test);
    let notes = p(&e.ws.join("notes.txt"));
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}cmd workbench.test.open {{\"path\": \"{notes}\"}}\nwait-for 20000 /active/text contains \"a needle\"\nwait-for 30000 /collab/docs/0/guests >= 1\n\
             wait-for 60000 /collab/marks/guestOpened == true\n\
             cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/fake == \"ready\"\n\
             cmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 120000 /agent/conns/0/turns/0/running == false\n\
             wait-for 10000 /active/text contains \"agent was here\"\n{GUEST_GONE}"
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\n{}\
             wait-for 120000 /active/text contains \"agent was here\"\ncmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"",
            mark("guestOpened")
        ),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
}

/// The Session Details view (Live Share's view): one row per


/// participant with its colour and where it is; a click on a row follows that participant;
/// the host's right click offers Follow, the role and Remove, and they act.
#[test]
fn session_details_view() {
    let e = env();
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}{}cmd ferrum.collab.showParticipants\nsettle\nwait-for 10000 /sessionView/rows >= 2\n\
             click-at /sessionView/rowRects/1/rect\nwait-for 10000 /collab/presence/follow/name == \"Guest\"\ncmd ferrum.collab.stopFollowing\n\
             rclick-at /sessionView/rowRects/1/rect\nwait-for 5000 /contextMenu contains \"Make Read-Only\"\nassert-state /contextMenu [\"Follow\", \"Make Read-Only\", \"Remove\"]\nkey escape\n\
             cmd ferrum.collab.makeReadOnly {{\"participant\": 1}}\nwait-for 10000 /collab/participants/1/role == \"readOnly\"\n\
             rclick-at /sessionView/rowRects/1/rect\nwait-for 5000 /contextMenu contains \"Make Read-Write\"\nkey escape\n{}{GUEST_GONE}",
            wait_mark("guestJoined"),
            mark("hostDone")
        ),
    );
    let l = link(&e, &mut h);
    let g = guest(&e, &l, &format!("{JOINED}{}{}cmd ferrum.collab.leave\nwait-for 20000 /collab/role == \"none\"", mark("guestJoined"), wait_mark("hostDone")));
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
}

/// Energy budgets for the session states that wait on a person: a

/// guest whose connection broke (the "Disconnected" banner with Rejoin, no retry by itself)
/// and a host showing a join card nobody has answered: no wake and no redraw on either side
/// while idle.
#[test]
fn waiting_states_cost_no_wakes() {
    let e = env();
    let probe = |name: &str| format!("dump-state {}\n", e.root.join(name).display());
    let mut h = host(
        &e,
        &format!(
            "{ACCEPT}wait-for 60000 /collab/marks/joined == true\ncmd ferrum.collab.test.dropGuest {{\"participant\": 1}}\nwait-for 30000 /collab/participants <= 1\ncmd notifications.clearAll\n{}\
             wait-for 60000 /collab/pending/0/name == \"Second\"\nblur\nsettle\nwait 500\n{}wait 3000\n{}{}{}\
             cmd ferrum.collab.reject\nwait-for 10000 /collab/events/rejected >= 1\nwait 300\n",
            mark("dropped"),
            probe("h0.json"),
            probe("h1.json"),
            mark("hostIdleDone"),
            wait_mark("guestIdleDone"),
        ),
    );
    let l = link(&e, &mut h);
    let mut g = guest(
        &e,
        &l,
        &format!(
            "{JOINED}cmd ferrum.collab.test.mark {{\"joined\": true}}\nwait-for 30000 /collab/phase == \"disconnected\"\ncmd notifications.clearAll\nblur\nsettle\nwait 500\n{}wait 3000\n{}{}{}",
            probe("g0.json"),
            probe("g1.json"),
            mark("guestIdleDone"),
            wait_mark("hostIdleDone"),
        ),
    );
    await_mark(&e, "dropped", &mut [&mut h, &mut g]);
    std::fs::create_dir_all(e.root.join("second-cfg")).unwrap();
    std::fs::write(e.root.join("second-cfg/settings.json"), json!({"ferrum.collab.userName": "Second"}).to_string()).unwrap();
    let second = ferrum(&e, &e.root.join("second-cfg"), "guest-home", "cmd ferrum.collab.test.mark {\"secondStarted\": true}\nwait-for 120000 /collab/phase == \"failed\"", &["--join".into(), l.clone()], None, &[]);
    std::fs::create_dir_all(e.root.join("second-cfg")).unwrap();
    let gr = g.finish();
    let hr = h.finish();
    let _ = second.finish();
    check(&gr, "guest");
    check(&hr, "host");
    let read = |n: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(e.root.join(n)).unwrap()).unwrap() };
    for (who, a, b) in [("host with a join card", read("h0.json"), read("h1.json")), ("disconnected guest", read("g0.json"), read("g1.json"))] {
        print_idle_changes(who, &a, &b);
        assert_eq!(a["wakes"], b["wakes"], "{who}: wakes while idle");
        assert_eq!(a["redraws"], b["redraws"], "{who}: redraws while idle");
    }
}

/// A guest joins with Remote development switched off: the guest window uses the remote
/// machinery, which the Remote switch never refuses for a collaboration guest.
#[test]
fn collaboration_guest_works_with_remote_off() {
    let e = env();
    std::fs::write(e.guest_cfg.join("settings.json"), json!({"ferrum.collab.userName": "Guest", "ferrum.features.remote": false}).to_string()).unwrap();
    let mut h = host(&e, &format!("{ACCEPT}wait-for 30000 /collab/marks/guestLoaded == true\ncmd ferrum.collab.end\nwait-for 5000 /modal != null\nadvance 500\nkey enter\nwait-for 10000 /collab/role == \"none\"\n"));
    let l = link(&e, &mut h);
    let g = guest(
        &e,
        &l,
        &format!("{JOINED}cmd workbench.test.open {{\"path\": \"/proj/notes.txt\"}}\nwait-for 20000 /active/text contains \"a needle\"\ncmd ferrum.collab.test.mark {{\"guestLoaded\": true}}\nwait-for 30000 /collab/role == \"none\""),
    );
    let gr = g.finish();
    let hr = h.finish();
    check(&gr, "guest");
    check(&hr, "host");
    assert_eq!(gr.state["features"]["remote"]["on"], false, "the guest ran with Remote off");
}
