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
        // A name with a leading "-" removes the variable.
        match k.strip_prefix('-') {
            Some(name) => cmd.env_remove(name),
            None => cmd.env(k, v),
        };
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
            assert!(lines.iter().all(|x| x.contains("[-T] [--] [devbox]") || x.contains("[-O] [exit] [--] [devbox]")), "{lines:#?}");
            // Quitting stops the control master.
            assert!(lines.last().is_some_and(|x| x.contains("[-O] [exit]")), "{lines:#?}");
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

/// A macOS host, an architecture without a server build, and an aarch64 host: the server for
/// `uname -m` is chosen (`FERRUM_SERVER_BIN_AARCH64`, here a fake aarch64 ELF that cannot
/// run on this machine: it is uploaded and verified, then the start fails).
#[test]
fn unsupported_hosts_and_the_server_per_architecture() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    let fake_uname = |s: &str, m: &str| {
        let d = e.root.join(format!("uname-{s}-{m}"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("uname"), format!("#!/bin/sh\ncase \"$1\" in -s) echo {s};; -m) echo {m};; *) echo {s};; esac\n")).unwrap();
        std::fs::set_permissions(d.join("uname"), std::fs::Permissions::from_mode(0o755)).unwrap();
        d.display().to_string()
    };
    let failed = |path: String, extra: &[(&str, &str)]| {
        let mut env = vec![("FAKE_REMOTE_PATH", path.as_str())];
        env.extend_from_slice(extra);
        run_full(&e, Some(Launcher::Ssh), "wait-for 60000 /remote/state == \"failed\"", &env, false)
    };
    let r = failed(fake_uname("Darwin", "arm64"), &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let why = r.state["remote"]["reason"].as_str().unwrap_or("").to_string();
    assert!(why.contains("runs macOS") && why.contains("not supported yet"), "{why}");
    let r = failed(fake_uname("Linux", "riscv64"), &[]);
    let why = r.state["remote"]["reason"].as_str().unwrap_or("").to_string();
    assert!(why.contains("this server's architecture is not supported yet: riscv64"), "{why}");
    assert!(installed(&e).is_empty(), "nothing installed for an unsupported host");
    // aarch64: a minimal ELF header with e_machine = AArch64 (static: no program headers).
    let mut elf = vec![0u8; 128];
    elf[..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2;
    elf[5] = 1;
    elf[18] = 0xB7;
    let blob = e.root.join("aarch64-server");
    std::fs::write(&blob, &elf).unwrap();
    let r = failed(fake_uname("Linux", "aarch64"), &[("FERRUM_SERVER_BIN_AARCH64", &blob.to_string_lossy())]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let inst = installed(&e);
    assert_eq!(inst.len(), 1, "{inst:?}");
    assert_eq!(std::fs::read(&inst[0]).unwrap(), elf, "the aarch64 build was installed");
    // No aarch64 build available: said so.
    let r = failed(fake_uname("Linux", "aarch64"), &[("FERRUM_SERVER_BIN_AARCH64", "")]);
    let why = r.state["remote"]["reason"].as_str().unwrap_or("").to_string();
    assert!(why.contains("not supported yet: aarch64"), "{why}");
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

/// Optional: the REAL OpenSSH client against a REAL `sshd` started at user level on a
/// loopback port with a temp host key (no root). `FERRUM_TEST_SSHD` = an sshd binary
/// (absolute; e.g. extracted from the distribution's `openssh-server` package),
/// `FERRUM_TEST_SSHD_LIBS` = an extra `LD_LIBRARY_PATH` for it. The client gets its options
/// through a wrapper that adds `-F <temp config>` (the user's `~/.ssh` is never read or
/// written); sshd sets the session's `HOME` to a temp folder (`SetEnv`), so the server is
/// installed there. Exercises the real ControlMaster, the login shell's parsing of the quoted
/// bootstrap commands, the upload and the server channel.
#[test]
#[ignore]
fn real_sshd_loopback() {
    use std::os::unix::fs::PermissionsExt;
    let Some(sshd) = std::env::var_os("FERRUM_TEST_SSHD") else {
        eprintln!("FERRUM_TEST_SSHD is not set: skipped");
        return;
    };
    let e = env();
    let d = e.root.join("sshd");
    let rhome = d.join("home");
    std::fs::create_dir_all(&rhome).unwrap();
    std::fs::write(rhome.join(".gitconfig"), "[user]\n\tname = Remote Tester\n\temail = r@t.example\n").unwrap();
    for k in ["hostkey", "clientkey"] {
        let st = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(d.join(k)).status().unwrap();
        assert!(st.success());
    }
    std::fs::copy(d.join("clientkey.pub"), d.join("authorized_keys")).unwrap();
    let port = 20000 + (std::process::id() % 20000) as u16;
    let ds = d.display();
    std::fs::write(
        d.join("sshd_config"),
        format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {ds}/hostkey\nPidFile {ds}/sshd.pid\nAuthorizedKeysFile {ds}/authorized_keys\n\
             StrictModes no\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPubkeyAuthentication yes\nSetEnv HOME={}\n",
            rhome.display()
        ),
    )
    .unwrap();
    let mut sshd_cmd = Command::new(&sshd);
    sshd_cmd.arg("-D").arg("-e").arg("-f").arg(d.join("sshd_config")).stdout(std::process::Stdio::null()).stderr(std::fs::File::create(d.join("sshd.log")).unwrap());
    if let Some(libs) = std::env::var_os("FERRUM_TEST_SSHD_LIBS") {
        sshd_cmd.env("LD_LIBRARY_PATH", libs);
    }
    let mut child = sshd_cmd.spawn().expect("start sshd");
    let t = std::time::Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(t.elapsed().as_secs() < 10, "sshd did not listen: {}", std::fs::read_to_string(d.join("sshd.log")).unwrap_or_default());
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap().trim().to_string();
    std::fs::write(
        d.join("ssh_config"),
        format!(
            "Host loopback\n  HostName 127.0.0.1\n  Port {port}\n  User {user}\n  IdentityFile {ds}/clientkey\n  IdentitiesOnly yes\n  UserKnownHostsFile {ds}/known_hosts\n  StrictHostKeyChecking no\n"
        ),
    )
    .unwrap();
    let bin = e.root.join("realbin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("ssh"), format!("#!/bin/sh\nexec /usr/bin/ssh -F '{ds}/ssh_config' \"$@\"\n")).unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let key = format!("ssh-remote+loopback:{}", e.ws.display());
    ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(&e.ws), false, None).unwrap();
    let f = e.ws.join("notes.txt");
    let script = format!(
        "wait-for 60000 /remote/state == \"connected\"\nwait-for 20000 /remote/tree contains \"src/\"\nsettle\n\
         {}key ctrl+end\ntype REAL\nkey ctrl+s\nwait-for 10000 /active/dirty == false\n\
         cmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
         type echo REAL-$((6*7)) $HOME\\n\nwait-term 10000 REAL-42",
        open_cmd(&f)
    );
    let state = e.root.join("real.json");
    let sp = e.root.join("real.txt");
    std::fs::write(&sp, format!("{}\ndump-state {}\n", deliberate(&script), state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(&sp).arg("--remote").arg("ssh-remote+loopback").arg(&e.ws);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_SERVER_BIN", server_bin())
        .env("HOME", &e.client)
        .env("XDG_RUNTIME_DIR", e.root.join("run"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("FERRUM_LOG", "info");
    let t0 = std::time::Instant::now();
    let out = common::output(&mut cmd);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(out.status.code(), Some(0), "{}\nsshd:\n{}", tail(&err), std::fs::read_to_string(d.join("sshd.log")).unwrap_or_default());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "a needle\nb changed\nREAL");
    let inst: Vec<PathBuf> = std::fs::read_dir(rhome.join(".ferrum-server")).unwrap().flatten().map(|x| x.path().join("ferrum-server")).filter(|p| p.is_file()).collect();
    assert_eq!(inst.len(), 1, "installed into the session's HOME");
    assert!(err.contains("sha256 verified on the host"), "{}", tail(&err));
    let st: Value = serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    assert_eq!(st["remote"]["label"], "SSH: loopback");
    eprintln!("real sshd loopback: connected, edited, saved, terminal in {:?}", t0.elapsed());
}

// ------------------------------------------------------------------- the server as a component

/// The ssh window with no `FERRUM_SERVER_BIN`: the build's component list names the real test
/// server (its size and hash), a `FakeRelease` on loopback serves it, the install directory and
/// the store are empty temporary directories (`target/debug` holds a real `ferrum-server` that
/// would match the list).
struct Comp {
    release: ferrum_components::fake_release::FakeRelease,
    path: String,
    env: Vec<(String, String)>,
    bytes: Vec<u8>,
}

fn comp(e: &Env) -> Comp {
    use ferrum_components::hash::{Sha256, to_hex};
    let bytes = std::fs::read(server_bin()).unwrap();
    let mut h = Sha256::new();
    h.update(&bytes);
    let version = env!("CARGO_PKG_VERSION");
    let file = format!("ferrum-server-{version}-x86_64");
    let manifest = e.root.join("components.tsv");
    std::fs::write(&manifest, format!("server-x86_64\t{file}\t{}\t{}\n", bytes.len(), to_hex(&h.finish()))).unwrap();
    let path = format!("/v{version}/{file}");
    let release = ferrum_components::fake_release::FakeRelease::start(vec![(path.clone(), bytes.clone())]).unwrap();
    std::fs::write(e.cfg.join("settings.json"), format!("{{\"ferrum.components.source\": \"{}\"}}", release.origin())).unwrap();
    let (install, store) = (e.root.join("install"), e.root.join("components"));
    std::fs::create_dir_all(&install).unwrap();
    let env = vec![
        ("-FERRUM_SERVER_BIN".to_string(), String::new()),
        ("FERRUM_TEST_COMPONENTS_MANIFEST".to_string(), manifest.display().to_string()),
        ("FERRUM_INSTALL_DIR".to_string(), install.display().to_string()),
        ("FERRUM_COMPONENTS_DIR".to_string(), store.display().to_string()),
    ];
    Comp { release, path, env, bytes }
}

fn run_comp(e: &Env, c: &Comp, script: &str) -> Run {
    run_comp_on(e, c, Launcher::Ssh, script)
}

fn run_comp_on(e: &Env, c: &Comp, l: Launcher, script: &str) -> Run {
    let env: Vec<(&str, &str)> = c.env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    run_full(e, Some(l), script, &env, false)
}

fn size_mb(c: &Comp) -> String {
    format!("{:.1} MB", c.bytes.len() as f64 / 1_000_000.0)
}

fn needs_text_for(c: &Comp, label: &str) -> String {
    format!("Ferrum needs its server for {label} ({} download).", size_mb(c))
}

fn needs_text(c: &Comp) -> String {
    needs_text_for(c, "SSH: devbox")
}

/// The server's exec line on the fake ssh: the channel that runs it.
fn executed_server(e: &Env) -> bool {
    remote_fakes::log_lines(&e.log).iter().any(|l| l.ends_with("--stdio']"))
}

const INSTALL: &str = "cmd ferrum.components.install {\"id\": \"server-x86_64\", \"then\": \"resumeRemote\"}";

fn downloaded_on_first_connect(l: Launcher) {
    let e = env();
    record_trust(&e, l, false);
    let c = comp(&e);
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         wait-for 5000 /remote/state == \"needsServer\"\n\
         assert-state /statusById/status.remote \"Needs the Ferrum server\"\n\
         {INSTALL}\n\
         wait-for 60000 /remote/state == \"connected\"\nsettle",
        needs_text_for(&c, &l.label())
    );
    let r = run_comp_on(&e, &c, l, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "connected");
    assert_eq!(uploads(&e), 1, "one upload");
    assert_eq!(c.release.hits(&c.path), 1, "one request to the release");
    let inst = installed(&e);
    assert_eq!(inst.len(), 1, "{inst:?}");
    assert_eq!(std::fs::read(&inst[0]).unwrap(), c.bytes);
    assert!(r.err.contains("sha256 verified on the host"), "{}", tail(&r.err));
}
both!(server_is_downloaded_on_first_connect, downloaded_on_first_connect);

#[test]
fn server_already_on_the_host_needs_no_download() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    // Another client installed this build's server in the host's install root.
    let dir = e.home.join(".ferrum-server").join(ferrum_remote::bootstrap::build_id(env!("CARGO_PKG_VERSION"), &c.bytes));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ferrum-server"), &c.bytes).unwrap();
    std::fs::set_permissions(dir.join("ferrum-server"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let r = run_comp(&e, &c, "wait-for 60000 /remote/state == \"connected\"\nsettle");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "connected");
    let toasts = r.state["notifications"].as_array().unwrap();
    assert!(toasts.iter().all(|t| !t.as_str().unwrap_or("").contains("needs its server")), "{toasts:?}");
    assert_eq!(c.release.hits(&c.path), 0, "no request to the release");
    assert_eq!(uploads(&e), 0, "no upload");
}

#[test]
fn tampered_server_download_is_refused() {
    use ferrum_components::fake_release::Fault;
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    c.release.set_fault(&c.path, Some(Fault::Tamper));
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         cmd ferrum.components.install {{\"id\": \"server-x86_64\", \"then\": \"resumeRemote\"}}\n\
         wait-for 60000 /notifications contains \"The download did not match the expected checksum. Nothing was installed.\"\n\
         settle",
        needs_text(&c)
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "needsServer", "{}", r.state["remote"]);
    assert_eq!(uploads(&e), 0, "nothing uploaded");
    assert!(!executed_server(&e), "nothing executed: {:#?}", remote_fakes::log_lines(&e.log));
    assert!(installed(&e).is_empty());
    // The prompt says the download did not happen and stays for another try.
    let toasts = r.state["notifications"].as_array().unwrap();
    assert!(toasts.iter().any(|t| t.as_str().is_some_and(|t| t.starts_with("The download failed."))), "{toasts:?}");
}

/// The prompt after a failed download of the server: what happened, in one short message with the
/// way out, and the question again.
fn failed_prompt(r: &Run) -> String {
    let toasts = r.state["notifications"].as_array().unwrap();
    toasts.iter().filter_map(|t| t.as_str()).find(|t| t.starts_with("The download failed.")).unwrap_or_else(|| panic!("no failed prompt: {toasts:?}")).to_string()
}

fn failed_with(fault: ferrum_components::fake_release::Fault) -> String {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    c.release.set_fault(&c.path, Some(fault));
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         cmd ferrum.components.install {{\"id\": \"server-x86_64\", \"then\": \"resumeRemote\"}}\n\
         wait-for 60000 /notifications contains \"The download failed.\"\n\
         settle",
        needs_text(&c)
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "needsServer", "{}", r.state["remote"]);
    failed_prompt(&r)
}

#[test]
fn a_missing_release_file_is_said_with_the_way_to_install_it() {
    let text = failed_with(ferrum_components::fake_release::Fault::Status(404));
    assert!(
        text.starts_with(
            "The download failed. The file was not found at the release (404). Use Install from File... with the file from the release page or the build's install-from-file folder. Ferrum still needs its server for "
        ),
        "{text}"
    );
    assert!(!text.contains("http") && !text.contains('?'), "{text}");
}

#[test]
fn a_server_error_and_a_bad_checksum_say_what_to_do() {
    use ferrum_components::fake_release::Fault;
    let text = failed_with(Fault::Status(503));
    assert!(text.starts_with("The download failed. The release server answered 503. Try again later, or use Install from File..."), "{text}");
    let text = failed_with(Fault::Tamper);
    assert!(text.starts_with("The download failed. The file did not match its checksum, so nothing was installed. Use Install from File..."), "{text}");
}

#[test]
fn a_refused_copy_is_said_to_be_refused() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    // A copy of the right size in the install directory with one bit changed.
    let mut bad = c.bytes.clone();
    bad[0] ^= 1;
    let dir = e.root.join("install/components/server-x86_64");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("ferrum-server-{}-x86_64", env!("CARGO_PKG_VERSION"))), bad).unwrap();
    let r = run_comp(&e, &c, "wait-for 60000 /remote/state == \"needsServer\"\nsettle");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let want = format!("The Ferrum server found on this computer did not match what this build expects, so it was not used. {}", needs_text(&c));
    assert!(r.state["notifications"].as_array().unwrap().iter().any(|t| t == want.as_str()), "{}", r.state["notifications"]);
    assert_eq!(uploads(&e), 0);
    assert!(!executed_server(&e));
}

#[test]
fn a_cancelled_download_leaves_the_connection_asking() {
    use ferrum_components::fake_release::Fault;
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    c.release.set_fault(&c.path, Some(Fault::Stall));
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         cmd ferrum.components.install {{\"id\": \"server-x86_64\", \"then\": \"resumeRemote\"}}\n\
         wait-for 20000 /components/jobs/server-x86_64/done > 0\n\
         cmd ferrum.components.cancel {{\"id\": \"server-x86_64\"}}\n\
         wait-for 20000 /notifications contains \"The download was cancelled. Ferrum still needs its server for SSH: devbox ({:.1} MB download).\"\n\
         settle",
        needs_text(&c),
        c.bytes.len() as f64 / 1_000_000.0
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "needsServer");
    assert_eq!(uploads(&e), 0);
    assert!(!executed_server(&e));
}

// ---- how a wait for the server ends

fn notified(r: &Run, text: &str) -> bool {
    r.state["notifications"].as_array().unwrap().iter().any(|t| t.as_str().is_some_and(|t| t.contains(text)))
}

/// A download that holds back after 1 MB until the script writes `release`.
fn hold(e: &Env, c: &Comp) -> String {
    let release = e.root.join("release");
    c.release.set_fault(&c.path, Some(ferrum_components::fake_release::Fault::HoldUntil { after: 1_000_000, release: release.clone() }));
    release.display().to_string()
}

#[test]
fn leaving_the_window_removes_the_prompt() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    let wait = format!("wait-for 60000 /notifications contains \"{}\"\n", needs_text(&c));
    // Close the remote connection: back to a local window with no needs-server notice.
    let r = run_comp(&e, &c, &format!("{wait}cmd workbench.action.remote.close\nsettle"));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["host"], "local");
    assert!(!notified(&r, "needs its server"), "{}", r.state["notifications"]);
    // Move to a container that does not exist (its start fails): no prompt
    // of its own replaces the old one, so only the window's leaving can have removed it.
    let script = format!("{wait}cmd remote-containers.attachToRunningContainer {{\"container\": \"nosuch\"}}\nwait-for 20000 /remote/state == \"failed\"\nsettle");
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "failed", "{}", r.state["remote"]);
    assert!(!notified(&r, "needs its server"), "the old prompt stayed: {}", r.state["notifications"]);
    // Control: the same move to a host that does need the server shows that host's prompt, and
    // only that one.
    let other = needs_text_for(&c, "SSH: other");
    let script = format!("{wait}cmd opensshremotes.openEmptyWindowInCurrentWindow {{\"host\": \"other\"}}\nwait-for 60000 /notifications contains \"{other}\"\nsettle");
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(!notified(&r, &needs_text(&c)), "{}", r.state["notifications"]);
    assert!(notified(&r, &other));
}

#[test]
fn a_download_that_cannot_start_asks_again_and_the_menu_is_the_way_back() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    // A source that is neither https nor an absolute folder: the download cannot start.
    std::fs::write(e.cfg.join("settings.json"), "{\"ferrum.components.source\": \"relative/dir\"}").unwrap();
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         click-toast Download\n\
         wait-for 20000 /notifications contains \"The download failed. A components source must be an https URL or an absolute folder path. Ferrum still needs its server for SSH: devbox\"\n\
         assert-state /remote/state \"needsServer\"\n\
         cmd notifications.clearAll\n\
         assert-state /toasts []\n\
         cmd workbench.action.remote.showMenu\n\
         wait-for 5000 /quickInput/items contains \"Download Ferrum server\"\n\
         assert-state /quickInput/items [\"Download Ferrum server\",\"Reconnect\",\"Close Remote Connection\",\"Reopen Folder Locally\",\"Connect Current Window to Host...\",\"Attach to Running Container...\",\"Connect to WSL\",\"Recent Remotes...\",\"Show Log\"]\n\
         key enter\n\
         wait-for 20000 /notifications contains \"The download failed.\"\n\
         cmd notifications.clearAll\n\
         cmd workbench.action.remote.showMenu\n\
         wait-for 5000 /quickInput/items contains \"Reconnect\"\n\
         key down\nkey enter\n\
         wait-for 20000 /notifications contains \"{}\"\n\
         assert-state /remote/state \"needsServer\"\nsettle",
        needs_text(&c),
        needs_text(&c)
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(uploads(&e), 0);
    assert!(!executed_server(&e));
}

/// The reason a download could not start is shown once, in the prompt, not also as an error.
#[test]
fn a_download_that_cannot_start_says_why_once() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    std::fs::write(e.cfg.join("settings.json"), "{\"ferrum.components.source\": \"relative/dir\"}").unwrap();
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         click-toast Download\n\
         wait-for 20000 /notifications contains \"The download failed.\"\nsettle",
        needs_text(&c)
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let n = r.state["notifications"].as_array().unwrap().iter().filter(|t| t.as_str().is_some_and(|t| t.contains("A components source must be"))).count();
    assert_eq!(n, 1, "{}", r.state["notifications"]);
    assert!(!r.state["notifications"].to_string().contains("Could not"), "{}", r.state["notifications"]);
}

/// The palette lists "Remote: Download Ferrum Server" only in a window that waits for it.
#[test]
fn the_download_command_is_in_the_palette_only_while_the_window_waits() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    let ask = "cmd workbench.action.showCommands\ntype Download Ferrum\nsettle";
    let r = run_comp(&e, &c, &format!("wait-for 60000 /notifications contains \"{}\"\n{ask}", needs_text(&c)));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(r.state["quickInput"]["items"].to_string().contains("Remote: Download Ferrum Server"), "{}", r.state["quickInput"]);
    // control: a local window, and a connected remote window, do not list it
    let r = run_full(&e, None, ask, &[], false);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(!r.state["quickInput"]["items"].to_string().contains("Download Ferrum Server"), "{}", r.state["quickInput"]);
    let r = run(&e, Launcher::Ssh, ask);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(!r.state["quickInput"]["items"].to_string().contains("Download Ferrum Server"), "{}", r.state["quickInput"]);
}

#[test]
fn a_download_from_the_components_command_resumes_the_waiting_connection() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    let release = hold(&e, &c);
    // Started with no follow-up, after the connection already asked.
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         cmd ferrum.components.install {{\"id\": \"server-x86_64\"}}\n\
         wait-for 20000 /components/jobs/server-x86_64/done > 0\n\
         write-file {release} go\n\
         wait-for 60000 /remote/state == \"connected\"\nsettle",
        needs_text(&c)
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "connected");
    assert_eq!(uploads(&e), 1);
    assert_eq!(c.release.hits(&c.path), 1);
}

#[test]
fn a_connection_that_needs_the_server_while_it_downloads_resumes_when_it_ends() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    let release = hold(&e, &c);
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         cmd ferrum.components.install {{\"id\": \"server-x86_64\"}}\n\
         wait-for 20000 /components/jobs/server-x86_64/done > 0\n\
         cmd ferrum.remote.reconnect\n\
         wait-for 60000 /notifications contains \"Ferrum is downloading its server for SSH: devbox ({}). It connects when the download is done.\"\n\
         assert-state /remote/state \"needsServer\"\n\
         write-file {release} go\n\
         wait-for 60000 /remote/state == \"connected\"\nsettle",
        needs_text(&c),
        size_mb(&c)
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "connected");
    assert_eq!(c.release.hits(&c.path), 1, "one download for both");
    assert!(!notified(&r, "is downloading its server"), "the notice goes when it connects");
}

#[test]
fn a_download_that_ends_after_the_window_moved_on_resumes_nothing() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    let release = hold(&e, &c);
    // The window is still a remote window when the download ends, but no longer one that waits
    // for this server (it moved to a container that failed to start): the phase check of `resume`
    // is what stops the connection, not the absence of a remote window.
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         {INSTALL}\n\
         wait-for 20000 /components/jobs/server-x86_64/done > 0\n\
         cmd remote-containers.attachToRunningContainer {{\"container\": \"nosuch\"}}\n\
         wait-for 20000 /remote/state == \"failed\"\n\
         write-file {release} go\n\
         wait-for 20000 /components/installed/server-x86_64 == \"downloaded\"\n\
         wait 1000\nsettle",
        needs_text(&c)
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["host"], "remote", "still a remote window: it never went local");
    assert_eq!(r.state["remote"]["state"], "failed", "no connection was started again: {}", r.state["remote"]);
    assert!(!r.err.contains("is here; connecting"), "resume went past the phase check: {}", tail(&r.err));
    assert_eq!(uploads(&e), 0);
    assert!(!executed_server(&e));
}

#[test]
fn a_late_end_of_a_cancelled_download_does_nothing() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    let release = hold(&e, &c);
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         {INSTALL}\n\
         wait-for 20000 /components/jobs/server-x86_64/done > 0\n\
         cmd ferrum.components.cancel {{\"id\": \"server-x86_64\"}}\n\
         wait-for 20000 /notifications contains \"The download was cancelled.\"\n\
         write-file {release} go\n\
         wait 1500\nsettle",
        needs_text(&c)
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "needsServer");
    assert_eq!(uploads(&e), 0);
    assert!(!executed_server(&e));
}

#[test]
fn the_status_tooltip_follows_the_download() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let c = comp(&e);
    let release = hold(&e, &c);
    let script = format!(
        "wait-for 60000 /notifications contains \"{}\"\n\
         assert-state /statusTooltips/status.remote \"SSH: devbox has no Ferrum server: download it to connect.\"\n\
         {INSTALL}\n\
         wait-for 20000 /components/jobs/server-x86_64/done > 0\n\
         assert-state /statusTooltips/status.remote \"Downloading the Ferrum server for SSH: devbox. It connects when the download is done.\"\n\
         write-file {release} go\n\
         wait-for 60000 /remote/state == \"connected\"",
        needs_text(&c)
    );
    let r = run_comp(&e, &c, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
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

// ---- the entry points that start a connection refuse with Remote off

/// Server channels the fake ssh was asked to open.
fn stdio_runs(e: &Env) -> usize {
    remote_fakes::log_lines(&e.log).iter().filter(|l| l.ends_with("--stdio']")).count()
}

/// A connected ssh window, then `entry` of the feature-entry test command (with Remote turned
/// off in the window first when `off`); returns the final state and the server channels opened.
fn remote_entry(entry: &str, off: bool) -> (Run, usize) {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let kill = if entry == "reconnect" { "cmd workbench.test.remote.kill\nwait-for 20000 /remote/state == \"disconnected\"\n" } else { "" };
    let sw = if off { ", \"switchOff\": true" } else { "" };
    let after = if off { "wait 800\n" } else { "wait-for 60000 /remote/state == \"connected\"\n" };
    let script = format!("{kill}cmd workbench.test.featureEntry {{\"feature\": \"remote\", \"entry\": \"{entry}\"{sw}}}\n{after}settle");
    let r = run(&e, Launcher::Ssh, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let n = stdio_runs(&e);
    (r, n)
}

fn entry_site(entry: &str) -> &'static str {
    match entry {
        "reconnect" => "reconnect",
        "taskExited" => "task_exited",
        "startSignIn" => "start_sign_in",
        _ => "resume",
    }
}

fn remote_off_refuses(entry: &str) {
    let (r, n) = remote_entry(entry, true);
    assert_eq!(n, 1, "{entry}: a second connection was started ({n})");
    let names = r.state["process"]["threadNames"].to_string();
    assert!(!names.contains("ferrum-remote-boot"), "{entry}: {names}");
    assert!(notified(&r, ferrum::features::Feature::Remote.off_text()), "{entry}: {}", r.state["notifications"]);
    // the window does not wait for a connection that will never start: it is failed, with the reason
    assert_eq!(r.state["remote"]["state"], "failed", "{entry}: {}", r.state["remote"]);
    assert!(r.state["remote"].to_string().contains("turned off"), "{entry}: {}", r.state["remote"]);
    assert!(r.state["featuresRefused"].to_string().contains(entry_site(entry)), "{entry}: {}", r.state["featuresRefused"]);
    // control: with Remote on the same entry connects again
    let (r, n) = remote_entry(entry, false);
    assert!(n >= 2, "control {entry}: {n}");
    assert_eq!(r.state["remote"]["state"], "connected");
    assert_eq!(r.state["featuresRefused"], serde_json::json!([]), "control {entry}");
}

/// The sign-in's own start (the terminal task that runs ssh) refuses too; the control starts it.
#[test]
fn remote_off_starts_no_sign_in_terminal() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let run_it = |off: bool| {
        let sw = if off { ", \"switchOff\": true" } else { "" };
        let script = format!("cmd workbench.test.featureEntry {{\"feature\": \"remote\", \"entry\": \"startSignIn\"{sw}}}\nwait 800\nsettle");
        let r = run(&e, Launcher::Ssh, &script);
        assert_eq!(r.code, 0, "{}", tail(&r.err));
        r
    };
    let r = run_it(true);
    assert_eq!(r.state["remote"]["state"], "failed", "{}", r.state["remote"]);
    assert!(r.state["featuresRefused"].to_string().contains("start_sign_in"));
    assert!(!notified(&r, "ssh needs you"), "{}", r.state["notifications"]);
    let r = run_it(false);
    assert!(notified(&r, "ssh needs you"), "control: {}", r.state["notifications"]);
}

/// A task exit that is not an ssh sign-in's end (the window is not signing in) raises no notice and
/// changes nothing, with Remote off or on.
#[test]
fn an_unrelated_task_exit_is_not_a_refusal() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let script = "cmd workbench.test.featureEntry {\"feature\": \"remote\", \"entry\": \"taskExitedOther\", \"switchOff\": true}\nwait 500\nsettle";
    let r = run(&e, Launcher::Ssh, script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "connected", "{}", r.state["remote"]);
    assert!(!notified(&r, ferrum::features::Feature::Remote.off_text()), "{}", r.state["notifications"]);
    assert_eq!(r.state["featuresRefused"], serde_json::json!([]));
}

#[test]
fn remote_off_starts_no_launcher_from_reconnect() {
    remote_off_refuses("reconnect");
}

#[test]
fn remote_off_starts_no_launcher_after_an_ssh_sign_in() {
    remote_off_refuses("taskExited");
}

#[test]
fn remote_off_starts_no_launcher_when_a_server_download_ends() {
    remote_off_refuses("resume");
}

/// A remote window whose Remote switch is off, however it got there, offers no Reconnect (it would
/// only refuse again) in the remote menu or in the failed-connection notice, and keeps both ways out.
#[test]
fn remote_off_offers_no_reconnect_but_keeps_the_two_ways_out() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let script = "cmd workbench.test.remote.kill\nwait-for 20000 /remote/state == \"disconnected\"\ncmd workbench.test.featureEntry {\"feature\": \"remote\", \"entry\": \"menu\", \"switchOff\": true}\nwait-for 5000 /quickInput/items contains \"Close Remote Connection\"\nsettle";
    let r = run(&e, Launcher::Ssh, script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let items = r.state["quickInput"]["items"].to_string();
    assert!(!items.contains("Reconnect"), "{items}");
    assert!(items.contains("Close Remote Connection") && items.contains("Reopen Folder Locally"), "{items}");
    let script = "cmd workbench.test.featureEntry {\"feature\": \"remote\", \"entry\": \"failedNotice\", \"switchOff\": true}\nsettle";
    let r = run(&e, Launcher::Ssh, script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let toasts = r.state["toasts"].to_string();
    assert!(toasts.contains("Could not connect to test"), "{toasts}");
    assert!(!toasts.contains("Reconnect") && !toasts.contains("Retry"), "{toasts}");
    assert!(toasts.contains("Close Remote"), "{toasts}");
    // control: with Remote on the menu does offer Reconnect when the window is not connected
    let script = "cmd workbench.test.remote.kill\nwait-for 20000 /remote/state == \"disconnected\"\ncmd workbench.test.featureEntry {\"feature\": \"remote\", \"entry\": \"menu\"}\nwait-for 5000 /quickInput/items contains \"Close Remote Connection\"\nsettle";
    let r = run(&e, Launcher::Ssh, script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(r.state["quickInput"]["items"].to_string().contains("Reconnect"), "{}", r.state["quickInput"]);
}

// ---- Remote turned off or on in a running window

const ASK_PRIMARY: &str = "wait-for 5000 /modal != null\nkey left\nkey enter\n";

fn user_says(e: &Env, id: &str) -> Option<bool> {
    let text = std::fs::read_to_string(e.cfg.join("settings.json")).ok()?;
    serde_json::from_str::<Value>(&text).ok()?.get(format!("ferrum.features.{id}")).and_then(Value::as_bool)
}

#[test]
fn turning_remote_off_in_a_remote_window_asks_then_closes_the_remote_folder() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let modal = e.root.join("modal.json");
    let script = format!(
        "cmd ferrum.features.disable {{\"id\": \"remote\"}}\nwait-for 5000 /modal != null\ndump-state {}\n{ASK_PRIMARY}wait-for 20000 /remote/host == \"local\"\nwait 800\nsettle",
        modal.display()
    );
    let r = run(&e, Launcher::Ssh, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let m: Value = serde_json::from_str(&std::fs::read_to_string(&modal).unwrap()).unwrap();
    assert_eq!(m["modal"]["message"], "Turning Remote development off closes the remote folder of this window.", "{}", m["modal"]);
    assert_eq!(m["modal"]["buttons"], serde_json::json!(["Close folder and turn off", "Cancel"]));
    assert_eq!(m["remote"]["state"], "connected", "nothing changes before the answer");
    assert_eq!(m["features"]["remote"]["on"], true);
    // after: a local window, the switch off, no connection, no stuck state
    assert_eq!(r.state["remote"]["host"], "local", "{}", r.state["remote"]);
    assert_eq!(r.state["features"]["remote"]["on"], false);
    assert_eq!(r.state["features"]["remote"]["commands"], 0);
    assert_eq!(user_says(&e, "remote"), Some(false));
    assert!(r.state["modal"].is_null());
    let names = r.state["process"]["threadNames"].to_string();
    assert!(!names.contains("ferrum-remote-bo"), "{names}");
    assert_eq!(r.state["process"]["children"].as_array().map_or(0, Vec::len), 0, "{}", r.state["process"]["children"]);
    assert!(!r.state["statusById"].as_object().unwrap().keys().any(|k| k.contains("remote")), "{}", r.state["statusById"]);
    // and on again: the commands and the indicator are back, nothing connects by itself
    let script = "cmd ferrum.features.enable {\"id\": \"remote\"}\nwait 800\nsettle";
    let r = run_full(&e, None, script, &[], false);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["features"]["remote"]["on"], true);
    assert!(r.state["features"]["remote"]["commands"].as_u64().unwrap() > 0);
    assert!(r.state["statusById"].as_object().unwrap().keys().any(|k| k.contains("remote")), "{}", r.state["statusById"]);
    assert_eq!(r.state["remote"]["host"], "local");
}

#[test]
fn cancel_leaves_the_remote_window_as_it_was() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let script = "cmd ferrum.features.disable {\"id\": \"remote\"}\nwait-for 5000 /modal != null\nkey enter\nwait 800\nsettle";
    let r = run(&e, Launcher::Ssh, script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "connected", "{}", r.state["remote"]);
    assert_eq!(r.state["features"]["remote"]["on"], true);
    assert_ne!(user_says(&e, "remote"), Some(false));
    assert!(r.state["modal"].is_null());
}

#[test]
fn a_hand_edit_turning_remote_off_returns_the_window_to_local_without_a_question() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let script = format!("write-file {}/settings.json {{\"ferrum.features.remote\": false}}\nwait-for 20000 /remote/host == \"local\"\nwait 500\nsettle", e.cfg.display());
    let r = run(&e, Launcher::Ssh, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["features"]["remote"]["on"], false);
    assert!(r.state["modal"].is_null(), "{}", r.state["modal"]);
    assert_eq!(r.state["remote"]["host"], "local");
    assert_eq!(user_says(&e, "remote"), Some(false));
}

/// A change of the setting with an unsaved remote document: the save prompt opens, nothing has ended, and
/// the notice does not say the folder was closed; on Cancel the window stays connected.
#[test]
fn a_hand_edit_with_an_unsaved_remote_file_does_not_say_the_folder_was_closed() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}key ctrl+end\ntype X\nwrite-file {}/settings.json {{\"ferrum.features.remote\": false}}\nwait-for 20000 /modal != null\ndump-state {}\nkey escape\nwait 800\nsettle",
        open_cmd(&f),
        e.cfg.display(),
        e.root.join("prompt.json").display()
    );
    let r = run(&e, Launcher::Ssh, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let p: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("prompt.json")).unwrap()).unwrap();
    assert!(!p["toasts"].to_string().contains("was closed"), "{}", p["toasts"]);
    assert_eq!(p["remote"]["state"], "connected", "{}", p["remote"]);
    // cancelled: still connected, and nothing says it was closed
    assert_eq!(r.state["remote"]["state"], "connected", "{}", r.state["remote"]);
    assert!(!r.state["toasts"].to_string().contains("was closed"), "{}", r.state["toasts"]);
}

/// The same edit, answered with Don't Save: the folder closes, and then the notice says so.
#[test]
fn a_hand_edit_with_an_unsaved_remote_file_says_it_after_dont_save() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}key ctrl+end\ntype X\nwrite-file {}/settings.json {{\"ferrum.features.remote\": false}}\nwait-for 20000 /modal != null\nkey right\nkey enter\nwait-for 20000 /remote/host == \"local\"\nwait 500\nsettle",
        open_cmd(&f),
        e.cfg.display()
    );
    let r = run(&e, Launcher::Ssh, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(r.state["toasts"].to_string().contains("Remote development was turned off in the settings. The remote folder was closed."), "{}", r.state["toasts"]);
}

/// The notice belongs to the prompt it was made for: after Cancel, a later switch to the local window
/// (Close Remote Connection, a core command that stays while Remote is off) does not post "turned off in the settings".
#[test]
fn a_cancelled_hand_edit_prompt_leaves_no_notice_for_a_later_switch() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}key ctrl+end\ntype X\nwrite-file {}/settings.json {{\"ferrum.features.remote\": false}}\nwait-for 20000 /modal != null\nkey escape\nwait 800\ncmd workbench.action.remote.close\nwait-for 20000 /modal != null\nkey right\nkey enter\nwait-for 20000 /remote/host == \"local\"\nwait 500\nsettle",
        open_cmd(&f),
        e.cfg.display()
    );
    let r = run(&e, Launcher::Ssh, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["host"], "local", "{}", r.state["remote"]);
    assert!(!r.state["toasts"].to_string().contains("turned off in the settings"), "{}", r.state["toasts"]);
}

/// Remote is off in a window that stays connected: Close Remote Connection runs (the registry does not
/// hide it) and returns the window to local.
#[test]
fn close_remote_connection_runs_with_remote_off_in_a_connected_window() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}key ctrl+end\ntype X\nwrite-file {}/settings.json {{\"ferrum.features.remote\": false}}\nwait-for 20000 /modal != null\nkey escape\nwait 800\nassert-state /remote/state \"connected\"\ncmd workbench.action.remote.close\nwait-for 20000 /modal != null\nkey right\nkey enter\nwait-for 20000 /remote/host == \"local\"\nsettle",
        open_cmd(&f),
        e.cfg.display()
    );
    let r = run(&e, Launcher::Ssh, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["host"], "local", "{}", r.state["remote"]);
}

/// The remote menu built by the real menu code, with Remote off, lists only the ways out, and its
/// first item works.
#[test]
fn the_remote_menu_with_remote_off_lists_only_the_ways_out_and_they_run() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}key ctrl+end\ntype X\nwrite-file {}/settings.json {{\"ferrum.features.remote\": false}}\nwait-for 20000 /modal != null\nkey escape\nwait 800\ncmd workbench.action.remote.showMenu\nwait-for 5000 /quickInput/items contains \"Close Remote Connection\"\ndump-state {}\nkey enter\nwait-for 20000 /modal != null\nkey right\nkey enter\nwait-for 20000 /remote/host == \"local\"\nsettle",
        open_cmd(&f),
        e.cfg.display(),
        e.root.join("menu.json").display()
    );
    let r = run(&e, Launcher::Ssh, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let m: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("menu.json")).unwrap()).unwrap();
    let items = m["quickInput"]["items"].to_string();
    for no in ["Connect to WSL", "Attach to Running Container", "Recent Remotes", "Connect Current Window", "Reconnect"] {
        assert!(!items.contains(no), "{items}");
    }
    assert!(items.contains("Reopen Folder Locally") && items.contains("Show Log"), "{items}");
    assert_eq!(r.state["remote"]["host"], "local", "{}", r.state["remote"]);
}

/// In a remote window with Remote off the palette lists the ways out.
#[test]
fn the_palette_in_a_connected_window_with_remote_off_lists_the_ways_out() {
    let e = env();
    record_trust(&e, Launcher::Ssh, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}key ctrl+end\ntype X\nwrite-file {}/settings.json {{\"ferrum.features.remote\": false}}\nwait-for 20000 /modal != null\nkey escape\nwait 800\ncmd workbench.action.showCommands\nsettle\ntype Close Remote\nsettle\ndump-state {}\nkey escape\ncmd workbench.action.showCommands\nsettle\ntype Show Remote Menu\nsettle",
        open_cmd(&f),
        e.cfg.display(),
        e.root.join("palette.json").display()
    );
    let r = run(&e, Launcher::Ssh, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let p: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("palette.json")).unwrap()).unwrap();
    assert!(p["quickInput"]["ids"].to_string().contains("workbench.action.remote.close"), "{}", p["quickInput"]);
    assert!(r.state["quickInput"]["ids"].to_string().contains("workbench.action.remote.showMenu"), "{}", r.state["quickInput"]);
}
