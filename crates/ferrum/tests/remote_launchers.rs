//! Remote windows over the SSH and container launchers, end to end on Linux without a remote
//! machine: the real `ferrum` binary (scripted headless mode) with `--remote
//! ssh-remote+devbox <folder>` / `--remote attached-container+<hex> <folder>`, and the fake
//! `ssh` / `docker` of `tests/remote_fakes` first on its PATH (Ferrum's program policy finds
//! them there). The fakes log their argv and run the remote side on this machine as the
//! "remote user" (home `root/home`), so the REAL bootstrap runs: probe (`uname`, the install
//! root), upload of the server binary over the launcher's stdin with the size + SHA-256
//! check, install under `~/.ferrum-server/<version>-<hash>/`, then the server channel.
//!
//! Scenarios, each for both launchers: connect + folder + indicator + upload (and no upload
//! the second time), edit / save + the save guard, terminal, search, git, link drop +
//! reconnect (with a save refused while disconnected), idle energy (0 app wakes, 0 server
//! context switches), typing latency with the server stalled. SSH only: the sign-in in the
//! integrated terminal, a refused connection, Connect to Host / + Add New SSH Host.
//! Containers only: Attach to Running Container. Agents: `agent_remote_ssh.rs` /
//! `agent_remote_container.rs`.
#![cfg(unix)]

mod common;
mod remote_fakes;

use remote_fakes::Launcher;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn server_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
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

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
    /// The remote user's home (the server is installed here).
    home: PathBuf,
    /// The client user's home (`~/.ssh/config`).
    client: PathBuf,
    fakes: PathBuf,
    log: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").args(args).current_dir(dir).env("GIT_CONFIG_NOSYSTEM", "1").env("HOME", dir).output().expect("git");
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("work").join("proj");
    let cfg = root.join("cfg");
    let home = root.join("home");
    let client = root.join("client");
    for d in [ws.join("src"), cfg.clone(), home.clone(), client.join(".ssh"), root.join("run")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(ws.join("src/main.rs"), "fn main() {\n    println!(\"needle one\");\n}\n").unwrap();
    std::fs::write(ws.join("notes.txt"), "a needle\nb\n").unwrap();
    git(&ws, &["init", "-q", "-b", "main"]);
    git(&ws, &["-c", "user.name=T", "-c", "user.email=t@e", "add", "."]);
    git(&ws, &["-c", "user.name=T", "-c", "user.email=t@e", "commit", "-qm", "init"]);
    std::fs::write(ws.join("notes.txt"), "a needle\nb changed\n").unwrap();
    std::fs::write(ws.join("new.txt"), "untracked needle\n").unwrap();
    std::fs::write(home.join(".gitconfig"), "[user]\n\tname = Remote Tester\n\temail = r@t.example\n").unwrap();
    std::fs::write(client.join(".ssh/config"), "Host devbox\n  HostName devbox.example\n  User me\n\nHost *.corp\n  User x\n\nHost other\n").unwrap();
    let fakes = remote_fakes::install(&root.join("fakebin"));
    let log = root.join("remote.log");
    Env { _dir: dir, root, ws, cfg, home, client, fakes, log }
}

fn record_trust(e: &Env, l: Launcher, trusted: bool) {
    let store = e.cfg.join("workspace-trust.json");
    let key = format!("{}:{}", l.key_prefix(), e.ws.display());
    ferrum::trust::record_key_to(&store, &key, ferrum::trust::identity_full(&e.ws), trusted, None).unwrap();
}

fn n() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

fn deliberate(script: &str) -> String {
    let mut out = String::new();
    for line in script.lines() {
        let op = line.split_whitespace().next().unwrap_or("");
        if ["key", "click", "tclick"].contains(&op) {
            out.push_str("advance 500\n");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

struct Run {
    code: i32,
    err: String,
    state: Value,
}

/// `remote`: `--remote <authority> <folder>` (else a local window without a folder);
/// `connect`: wait for the connection and the folder first.
fn run_full(e: &Env, l: Option<Launcher>, script: &str, env: &[(&str, &str)], connect: bool) -> Run {
    let state = e.root.join(format!("state-{}.json", n()));
    let sp = e.root.join(format!("script-{}.txt", n()));
    let prelude = if connect { "wait-for 60000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n" } else { "" };
    std::fs::write(&sp, format!("{prelude}{}\ndump-state {}\n", deliberate(script), state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(&sp);
    if let Some(l) = l {
        cmd.arg("--remote").arg(l.authority()).arg(&e.ws);
    }
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_SERVER_BIN", server_bin())
        .env("HOME", &e.client)
        .env("FAKE_REMOTE_HOME", &e.home)
        .env("FAKE_REMOTE_LOG", &e.log)
        .env("SHELL", "/bin/sh")
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("XDG_RUNTIME_DIR", e.root.join("run"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", format!("{}:/usr/bin:/bin", e.fakes.display()))
        .env("FERRUM_LOG", std::env::var("FERRUM_TEST_LOG").unwrap_or_else(|_| "info".into()));
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    Run { code: out.status.code().unwrap_or(-1), err, state: v }
}

fn run(e: &Env, l: Launcher, script: &str) -> Run {
    run_full(e, Some(l), script, &[], true)
}

fn tail(s: &str) -> String {
    s.lines().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
}

fn installed(e: &Env) -> Vec<PathBuf> {
    let root = e.home.join(".ferrum-server");
    std::fs::read_dir(&root).map(|rd| rd.flatten().map(|d| d.path().join("ferrum-server")).filter(|p| p.is_file()).collect()).unwrap_or_default()
}

/// Lines of the fake's log that ran the install script (it streams the binary).
fn uploads(e: &Env) -> usize {
    remote_fakes::log_lines(&e.log).iter().filter(|l| l.contains("mkdir -p \"$d\"")).count()
}

macro_rules! both {
    ($name:ident, $body:ident) => {
        mod $name {
            #[test]
            fn ssh() {
                super::$body(super::Launcher::Ssh);
            }
            #[test]
            fn container() {
                super::$body(super::Launcher::Container);
            }
        }
    };
}

// ------------------------------------------------------------------------------ scenarios

fn connect_and_upload(l: Launcher) {
    let e = env();
    record_trust(&e, l, false);
    let label = l.label();
    let r = run(&e, l, &format!("wait-for 10000 /remote/tree contains \"src/\"\nassert-state /statusById/status.remote \"{label}\""));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let rm = &r.state["remote"];
    assert_eq!(rm["state"], "connected");
    assert_eq!(rm["label"], label.as_str());
    assert_eq!(rm["authority"], l.key_prefix().as_str());
    assert_eq!(rm["title"], format!("proj [{label}] - Ferrum"));
    assert_eq!(rm["home"], e.home.to_string_lossy().as_ref(), "the server runs as the remote user");
    assert_eq!(rm["trustKey"], format!("{}:{}", l.key_prefix(), e.ws.display()));
    // Installed into the remote user's home, verified (the binary is byte-identical).
    let inst = installed(&e);
    assert_eq!(inst.len(), 1, "{inst:?}");
    let dir = inst[0].parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
    assert!(dir.starts_with(&format!("{}-", env!("CARGO_PKG_VERSION"))), "{dir}");
    assert_eq!(std::fs::read(&inst[0]).unwrap(), std::fs::read(server_bin()).unwrap());
    assert_eq!(uploads(&e), 1);
    assert!(r.err.contains("sha256 verified on the host"), "{}", tail(&r.err));
    // argv: never a prompt in the background, the destination / container after `--`.
    let lines = remote_fakes::log_lines(&e.log);
    match l {
        Launcher::Ssh => {
            assert!(lines.iter().all(|x| x.contains("[BatchMode=yes]")), "{lines:#?}");
            assert!(lines.iter().all(|x| x.contains("[-T] [--] [devbox]")), "{lines:#?}");
            assert!(lines.iter().any(|x| x.contains("[ControlMaster=auto]") && x.contains("[ControlPersist=600]")), "the master: {lines:#?}");
            let ctl = e.root.join("run").join("ferrum-ssh");
            assert!(lines.iter().all(|x| x.contains(&format!("[ControlPath={}/%C]", ctl.display()))), "{lines:#?}");
            assert!(lines.iter().any(|x| x.ends_with("--stdio']") && x.contains("[ControlMaster=no]")), "server channel: {lines:#?}");
        }
        Launcher::Container => {
            assert!(lines.iter().all(|x| x.starts_with("docker [exec] [-i] [--] [devbox] ")), "{lines:#?}");
            assert!(lines.iter().any(|x| x.ends_with("ferrum-server] [--stdio]")), "{lines:#?}");
        }
    }
    // The second connection finds the same build installed: no upload.
    let r = run(&e, l, "wait-for 10000 /remote/tree contains \"src/\"");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(uploads(&e), 1, "uploaded again");
    assert_eq!(installed(&e).len(), 1);
}
both!(connect_open_folder_and_upload, connect_and_upload);

fn open_cmd(p: &Path) -> String {
    format!("cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 10000 /active/loaded == true\n", p.display())
}

fn edit_save_and_guard(l: Launcher) {
    let e = env();
    record_trust(&e, l, false);
    let f = e.ws.join("notes.txt");
    let fp = f.display();
    let script = format!(
        "{open}assert-state /active/remote true\nkey ctrl+end\ntype MINE\nkey ctrl+s\nwait-for 10000 /active/dirty == false\n\
         dump-state {saved}\n\
         type X\nwrite-file {fp} external two, longer\\n\nwait-for 10000 /active/conflict == true\n\
         key ctrl+s\nwait-for 5000 /modal/buttons == [\"Overwrite\",\"Compare\",\"Cancel\"]\nkey tab\nkey enter\nwait-for 10000 /active/dirty == false",
        open = open_cmd(&f),
        saved = e.root.join("saved.json").display()
    );
    let r = run(&e, l, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["modal"]);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("saved.json")).unwrap()).unwrap();
    assert_eq!(saved["active"]["text"], "a needle\nb changed\nMINE");
    // The guard stopped the save that would have overwritten the external change until the
    // user chose Overwrite; then the server wrote the editor's text.
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "a needle\nb changed\nMINEX");
}
both!(edit_and_save_with_the_save_guard, edit_save_and_guard);

const SEARCH: &str = "/sidebarViews/1/state";
const SCM: &str = "/sidebarViews/2/state";

fn terminal_search_git(l: Launcher) {
    let e = env();
    record_trust(&e, l, false);
    let ws = e.ws.display();
    let script = format!(
        "key ctrl+shift+h\ntype needle\nwait-state 10000 {SEARCH}/results 3\nwait-state {SEARCH}/status \"done\"\nkey escape\n\
         wait-for 10000 {SCM}/changes contains \"notes.txt\"\n\
         cmd git.stage {{\"path\": \"{ws}/notes.txt\"}}\nwait-for 10000 {SCM}/staged contains \"notes.txt\"\n\
         cmd workbench.view.scm\ntype commit over the launcher\ncmd git.commit\nwait-for 10000 /notifications contains \"Committed.\"\n\
         cmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
         type export PS1='R> '\\n\nwait-term 10000 R>\ntype echo HELLO-$((6*7)) $HOME && pwd\\n\nwait-term 10000 HELLO-42\nwait-term 10000 {ws}"
    );
    let r = run(&e, l, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(git(&e.ws, &["log", "--oneline"]).contains("commit over the launcher"));
    // The commit used the REMOTE user's git identity (the server's login environment).
    assert!(git(&e.ws, &["log", "-1", "--format=%an"]).contains("Remote Tester"));
    let t = &r.state["panelViews"][1]["state"]["tabs"][0];
    assert_eq!(t["remote"], true);
}
both!(terminal_search_and_git, terminal_search_git);

fn link_drop(l: Launcher) {
    let e = env();
    record_trust(&e, l, false);
    let label = l.label();
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{open}key ctrl+end\ntype OFFLINE\n\
         cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\n\
         wait-for 5000 /notifications contains \"Disconnected from {label}\"\n\
         assert-state /statusById/status.remote \"Disconnected from {label}\"\n\
         key ctrl+s\nwait-for 5000 /toasts contains \"Not connected to {label}\"\nassert-state /active/dirty true\n\
         click-toast Reconnect\nwait-for 60000 /remote/state == \"connected\"\nassert-state /remote/generation 2\n\
         wait-for 10000 /remote/tree contains \"src/\"\nkey ctrl+s\nwait-for 10000 /active/dirty == false",
        open = open_cmd(&f)
    );
    let r = run(&e, l, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["toasts"]);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "a needle\nb changed\nOFFLINE");
    assert!(r.state["notifications"].as_array().unwrap().iter().any(|n| n.as_str() == Some(&format!("Reconnected to {label}."))));
    assert_eq!(uploads(&e), 1, "a reconnect finds the server installed");
}
both!(link_drop_and_reconnect, link_drop);

fn idle(l: Launcher) {
    let e = env();
    record_trust(&e, l, false);
    let probe = e.root.join("before.json");
    let script = format!(
        "wait-for 10000 /remote/tree contains \"src/\"\ncmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
         type export PS1='I> '\\n\nwait-term 10000 I>\nwait 3000\nsettle\ndump-state {}\nwait 4000\n",
        probe.display()
    );
    let r = run(&e, l, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let before: Value = serde_json::from_str(&std::fs::read_to_string(&probe).unwrap()).unwrap();
    let wakes = r.state["wakes"].as_u64().unwrap() - before["wakes"].as_u64().unwrap();
    let redraws = r.state["redraws"].as_u64().unwrap() - before["redraws"].as_u64().unwrap();
    assert_eq!((wakes, redraws), (0, 0), "an idle {} window woke {wakes} times / redrew {redraws} times", l.label());
    let ctxt = r.state["remote"]["serverCtxt"].as_u64().expect("server context switches") - before["remote"]["serverCtxt"].as_u64().unwrap();
    assert_eq!(ctxt, 0, "the idle server switched context {ctxt} times in 4 s");
    assert_eq!(r.state["remote"]["linkBytes"], before["remote"]["linkBytes"], "bytes moved on an idle link");
    eprintln!("{}: idle 4 s: app wakes {wakes}, redraws {redraws}, server context switches {ctxt}", l.label());
}
both!(idle_window_does_not_wake, idle);

fn typing(l: Launcher) {
    let e = env();
    record_trust(&e, l, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}cmd workbench.test.remote.timeout {{\"ms\": 600}}\ncmd workbench.test.remote.stop\n\
         key ctrl+end\nbench-type 300\nkey ctrl+s\nwait-for 15000 /toasts contains \"did not complete\"\nassert-state /active/dirty true\n\
         dump-state {}\ncmd workbench.test.remote.cont\ncmd workbench.test.remote.timeout {{\"ms\": 30000}}\nkey ctrl+s\nwait-for 15000 /active/dirty == false",
        open_cmd(&f),
        e.root.join("stalled.json").display()
    );
    let r = run(&e, l, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["toasts"]);
    let st: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("stalled.json")).unwrap()).unwrap();
    let p95 = st["benchType"]["p95_ms"].as_f64().expect("bench-type stats");
    assert!(p95 < 50.0, "typing p95 {p95} ms with the server stalled ({})", l.label());
    eprintln!("{}: typing p95 {p95:.2} ms with the server stalled", l.label());
}
both!(typing_never_waits_for_the_link, typing);

// ------------------------------------------------------------------------------ SSH only

/// ssh needs a password: the background bootstrap never prompts; the first connection runs
/// in the integrated terminal, the user answers ssh there, and the bootstrap goes on (on
/// Unix through the control master that terminal connection left).
#[test]
fn ssh_sign_in_runs_in_the_integrated_terminal() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let marker = e.root.join("signed-in");
    let script = "wait-for 30000 /remote/state == \"signingIn\"\nassert-state /statusById/status.remote \"SSH: devbox: sign in in the terminal…\"\n\
                  wait-for 10000 /notifications contains \"ssh needs you\"\n\
                  wait-term 10000 password:\ntype secret\\n\n\
                  wait-for 60000 /remote/state == \"connected\"\nwait-for 20000 /remote/tree contains \"src/\"";
    let r = run_full(&e, Some(Launcher::Ssh), script, &[("FAKE_SSH_NEED_SIGNIN", &marker.to_string_lossy())], false);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(marker.exists());
    let lines = remote_fakes::log_lines(&e.log);
    let interactive: Vec<&String> = lines.iter().filter(|x| !x.contains("[BatchMode=yes]")).collect();
    assert_eq!(interactive.len(), 1, "exactly one interactive ssh (in the terminal): {lines:#?}");
    assert!(interactive[0].contains("[ControlMaster=auto]") && interactive[0].contains("[--] [devbox]"), "{}", interactive[0]);
    // No password ever on a command line.
    assert!(!lines.iter().any(|x| x.contains("secret")), "{lines:#?}");
}

#[test]
fn ssh_errors_are_shown_and_nothing_retries() {
    let e = env();
    let r = run_full(&e, Some(Launcher::Ssh), "wait-for 30000 /remote/state == \"failed\"\nwait-for 5000 /toasts contains \"Connection refused\"", &[("FAKE_SSH_REFUSE", "1")], false);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let n = remote_fakes::log_lines(&e.log).len();
    assert_eq!(n, 1, "one attempt, no retries");
    let toast = r.state["toasts"].as_array().unwrap().iter().find(|t| t["key"] == "remote.failed").expect("failure toast");
    assert_eq!(toast["buttons"], serde_json::json!(["Retry", "Show Log", "Close Remote"]));
    // A host name that would be an ssh option is refused before anything runs.
    let out = Command::new(env!("CARGO_BIN_EXE_ferrum")).args(["--remote", "ssh-remote+-oProxyCommand=touch /tmp/x", "--no-render"]).env("FERRUM_CONFIG_DIR", &e.cfg).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown remote"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(remote_fakes::log_lines(&e.log).len(), n, "nothing was run");
}

/// "Connect to Host..." lists the user's ssh config hosts (no wildcards); "+ Add New SSH
/// Host..." shows the lines and writes them only after Add; picking a host connects.
#[test]
fn connect_to_host_pick_and_add_new_host() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let script = "cmd opensshremotes.openEmptyWindowInCurrentWindow\nwait-for 10000 /quickInput/items contains \"devbox\"\n\
                  assert-state /quickInput/items [\"devbox\",\"other\",\"+ Add New SSH Host...\",\"Connect to a Host by Name...\",\"Configure SSH Hosts...\"]\nkey escape\n\
                  cmd opensshremotes.addNewSshHost\ntype -p 2222 me@newbox.example\nkey enter\n\
                  wait-for 5000 /toasts contains \"Host newbox.example\"\n\
                  click-toast Add\nwait-for 5000 /toasts contains \"added to the SSH configuration\"\n\
                  cmd workbench.action.remote.showMenu\nwait-for 5000 /quickInput/items contains \"Attach to Running Container...\"\nkey escape\n\
                  cmd opensshremotes.openEmptyWindowInCurrentWindow\nwait-for 10000 /quickInput/items contains \"newbox.example\"\n\
                  key enter\nwait-for 60000 /remote/state == \"connected\"\nassert-state /remote/label \"SSH: devbox\"";
    let cfg = e.client.join(".ssh/config");
    let before = std::fs::read_to_string(&cfg).unwrap();
    let r = run_full(&e, None, script, &[], false);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["toasts"]);
    let after = std::fs::read_to_string(&cfg).unwrap();
    assert_eq!(after, format!("{before}\nHost newbox.example\n  HostName newbox.example\n  User me\n  Port 2222\n"));
}

// ------------------------------------------------------------------------ containers only

#[test]
fn attach_to_running_container_pick() {
    let e = env();
    let script = "cmd remote-containers.attachToRunningContainer\nwait-for 10000 /quickInput/items contains \"devbox\"\nkey enter\n\
                  wait-for 60000 /remote/state == \"connected\"\nassert-state /statusById/status.remote \"Container: devbox\"\n\
                  cmd workbench.action.remote.showMenu\nwait-for 5000 /quickInput/items contains \"Close Remote Connection\"\n\
                  assert-state /quickInput/items [\"Close Remote Connection\",\"Connect Current Window to Host...\",\"Attach to Running Container...\",\"Connect to WSL\",\"Recent Remotes...\",\"Show Log\"]\nkey escape";
    let r = run_full(&e, None, script, &[], false);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["authority"], "attached-container+646576626f78");
    assert_eq!(r.state["title"], "[Container: devbox] - Ferrum");
    assert!(remote_fakes::log_lines(&e.log).iter().any(|x| x.starts_with("docker [ps]")));
}
