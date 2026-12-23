//! Git sync end to end (VS Code's Synchronize Changes / Pull / Push / Fetch / Publish): the
//! real `ferrum` binary in scripted headless mode on real repositories with LOCAL bare
//! repositories as "origin" (no network: an authentication failure is simulated by a
//! loopback HTTP server that always answers 401). The same core flows run through the
//! local server harness for the remote (WSL) host.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    origin: PathBuf,
    /// The user's clone (the folder Ferrum opens).
    ws: PathBuf,
    /// Another clone that pushes commits the user does not have yet.
    other: PathBuf,
    cfg: PathBuf,
    home: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("HOME", dir)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn ident(r: &Path) {
    for (k, v) in [("user.name", "Test"), ("user.email", "t@example.com"), ("commit.gpgsign", "false"), ("core.autocrlf", "false"), ("pull.rebase", "false")] {
        git(r, &["config", k, v]);
    }
}

fn commit(r: &Path, file: &str, text: &str) {
    std::fs::write(r.join(file), text).unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-qm", file]);
}

/// origin (bare) <- ws (upstream origin/main) and other (a second clone).
fn env_with(trusted: bool, settings: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let cfg = root.join("cfg");
    let home = root.join("home");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".gitconfig"), "[user]\n\tname = Test\n\temail = t@example.com\n").unwrap();
    git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    let origin = root.join("origin.git");
    let ws = root.join("work").join("proj");
    std::fs::create_dir_all(&ws).unwrap();
    git(&ws, &["init", "-q", "-b", "main"]);
    ident(&ws);
    commit(&ws, "a.txt", "base\n");
    git(&ws, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&ws, &["push", "-q", "-u", "origin", "main"]);
    git(&root, &["clone", "-q", origin.to_str().unwrap(), "other"]);
    let other = root.join("other");
    ident(&other);
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, trusted).unwrap();
    std::fs::write(cfg.join("settings.json"), settings.to_string()).unwrap();
    Env { _dir: dir, root, origin, ws, other, cfg, home }
}

fn env() -> Env {
    env_with(true, json!({}))
}

fn n() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// The dialog input guard runs on the virtual clock: a deliberate pause before keys / clicks.
fn deliberate(script: &str) -> String {
    let mut out = String::new();
    for line in script.lines() {
        let op = line.split_whitespace().next().unwrap_or("");
        if ["key", "click", "click-toast"].contains(&op) {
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

fn tail(s: &str) -> String {
    s.lines().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
}

fn run_env(e: &Env, script: &str, extra_env: &[(&str, &str)]) -> Run {
    let state = e.root.join(format!("state-{}.json", n()));
    let sp = e.root.join(format!("script-{}.txt", n()));
    std::fs::write(&sp, format!("{}\ndump-state {}\n", deliberate(script), state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&sp)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", &e.home)
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_SSH_COMMAND")
        .env("FERRUM_LOG", "warn");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    Run { code: out.status.code().unwrap_or(-1), err, state: v }
}

fn run(e: &Env, script: &str) -> Run {
    run_env(e, script, &[])
}

const READY: &str = "wait-for 30000 /statusById/status.scm.branch != null\nsettle\n";
const SYNC: &str = "/statusById/status.scm.sync";
/// `TIMER_USER_BASE + 0x5C11` (`scm::sync::TIMER_AUTOFETCH`).
const TIMER_AUTOFETCH: u64 = 1000 + 0x5C11;

fn toasts(st: &Value) -> Vec<Value> {
    st["toasts"].as_array().cloned().unwrap_or_default()
}

fn toast_with(st: &Value, needle: &str) -> Option<Value> {
    toasts(st).into_iter().find(|t| t["message"].as_str().is_some_and(|m| m.contains(needle)))
}

fn output_state(st: &Value) -> Value {
    st["panelViews"].as_array().and_then(|a| a.iter().find(|v| v["id"] == "workbench.panel.output")).map(|v| v["state"].clone()).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------------- local

#[test]
fn status_item_shows_vscode_counts_and_fetch_updates_them() {
    let e = env();
    commit(&e.other, "o1.txt", "1\n");
    commit(&e.other, "o2.txt", "2\n");
    git(&e.other, &["push", "-q"]);
    commit(&e.ws, "mine.txt", "m\n");
    let r = run(&e, &format!(
        "{READY}wait-for 20000 {SYNC} == \"0\u{2193} 1\u{2191}\"\n\
         dump-state {}\n\
         cmd git.fetch\nwait-for 20000 {SYNC} == \"2\u{2193} 1\u{2191}\"\nsettle",
        e.root.join("before.json").display()
    ));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    // VS Code: the branch item has no counts; the sync item right of it has them.
    assert_eq!(r.state["statusById"]["status.scm.branch"], "main");
    assert_eq!(r.state["statusTooltips"]["status.scm.sync"], "Pull 2 and push 1 commits between origin/main", "{}", r.state["statusTooltips"]);
    let before: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("before.json")).unwrap()).unwrap();
    assert_eq!(before["statusTooltips"]["status.scm.sync"], "Push 1 commits to origin/main");
    // A manual fetch is silent on success.
    assert!(toasts(&r.state).is_empty(), "{:?}", toasts(&r.state));
    assert_eq!(r.state["scm"]["sync"]["last"]["ok"], true);
    // The SCM view offers the Sync Changes button (nothing to commit).
    let scm = &r.state["sidebarViews"][2]["state"];
    assert_eq!(scm["sync"]["started"], 1, "{scm}");
}

#[test]
fn sync_confirmation_cancel_does_nothing_ok_pulls_then_pushes() {
    let e = env();
    commit(&e.other, "o1.txt", "1\n");
    git(&e.other, &["push", "-q"]);
    commit(&e.ws, "mine.txt", "m\n");
    let origin_before = git(&e.origin, &["rev-parse", "main"]);
    let r = run(&e, &format!(
        "{READY}cmd git.fetch\nwait-for 20000 {SYNC} == \"1\u{2193} 1\u{2191}\"\n\
         cmd git.sync\n\
         assert-state /modal/message \"This action will pull and push commits from and to 'origin/main'.\"\n\
         assert-state /modal/buttons [\"OK\",\"OK, Don't Show Again\",\"Cancel\"]\n\
         assert-state /modal/default \"Cancel\"\n\
         key enter\nassert-state /modal null\nsettle\n\
         assert-state /scm/sync/started 1\n\
         cmd git.sync\nkey left\nkey left\nassert-state /modal/selected \"OK\"\nkey enter\n\
         wait-for 30000 /scm/sync/last/op == \"Sync {{ rebase: false }}\"\n\
         wait-for 20000 {SYNC} == \"\"\nsettle"
    ));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["scm"]["sync"]["last"]["ok"], true, "{}", r.state["scm"]["sync"]);
    // Pulled (the other clone's commit is here) and pushed (origin has ours).
    assert!(e.ws.join("o1.txt").exists());
    assert_ne!(git(&e.origin, &["rev-parse", "main"]), origin_before);
    assert!(git(&e.origin, &["log", "--format=%s", "main"]).contains("mine.txt"));
    // The setting was not touched by a plain OK.
    assert!(!std::fs::read_to_string(e.cfg.join("settings.json")).unwrap().contains("confirmSync"));
    // Success is silent; the Git channel has the commands.
    assert!(toasts(&r.state).is_empty(), "{:?}", toasts(&r.state));
    let out = output_state(&r.state);
    let lines: Vec<String> = out["gitTail"].as_array().unwrap().iter().filter_map(|v| v.as_str().map(String::from)).collect();
    assert!(lines.iter().any(|l| l.contains("> git pull --tags origin main")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("> git push origin main:main")), "{lines:?}");
}

#[test]
fn dont_show_again_writes_the_user_setting_and_the_next_sync_asks_nothing() {
    let e = env();
    commit(&e.ws, "mine.txt", "m\n");
    let r = run(&e, &format!(
        "{READY}cmd git.sync\nkey left\nkey enter\n\
         wait-for 30000 /scm/sync/last/ok == true\n\
         wait-for 20000 {SYNC} == \"\"\n\
         cmd git.sync\nassert-state /modal null\n\
         wait-for 30000 /scm/sync/started == 2\nwait-for 30000 /scm/sync/running == null\nsettle"
    ));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let s: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(s["git.confirmSync"], false, "{s}");
    assert!(git(&e.origin, &["log", "--format=%s", "main"]).contains("mine.txt"));
}

#[test]
fn conflicting_pull_stops_does_not_push_and_offers_the_git_log() {
    let e = env_with(true, json!({ "git.confirmSync": false }));
    commit(&e.other, "a.txt", "theirs\n");
    git(&e.other, &["push", "-q"]);
    commit(&e.ws, "a.txt", "mine\n");
    let origin_before = git(&e.origin, &["rev-parse", "main"]);
    let r = run(&e, &format!(
        "{READY}cmd git.sync\nwait-for 30000 /scm/sync/last/ok == false\nsettle\n\
         dump-state {}\n\
         click-toast Open Git Log\nsettle",
        e.root.join("err.json").display()
    ));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let st: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("err.json")).unwrap()).unwrap();
    assert_eq!(st["scm"]["sync"]["last"]["error"], "Conflict", "{}", st["scm"]["sync"]);
    let t = toast_with(&st, "There are merge conflicts").unwrap_or_else(|| panic!("{:?}", toasts(&st)));
    assert_eq!(t["buttons"], json!(["Show Changes", "Open Git Log"]));
    assert_eq!(git(&e.origin, &["rev-parse", "main"]), origin_before, "pushed after a failed pull");
    // Open Git Log: the Output panel on the Git channel.
    let out = output_state(&r.state);
    assert_eq!(out["channel"], "Git", "{out}");
    assert!(out["gitTail"].to_string().contains("CONFLICT"), "{out}");
}

#[test]
fn rejected_push_shows_vscode_message() {
    let e = env();
    commit(&e.other, "o1.txt", "1\n");
    git(&e.other, &["push", "-q"]);
    commit(&e.ws, "mine.txt", "m\n");
    let r = run(&e, &format!("{READY}cmd git.push\nwait-for 30000 /scm/sync/last/ok == false\nsettle"));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["scm"]["sync"]["last"]["error"], "PushRejected");
    let t = toast_with(&r.state, "Can't push refs to remote. Try running \"Pull\" first to integrate your changes.")
        .unwrap_or_else(|| panic!("{:?}", toasts(&r.state)));
    assert_eq!(t["buttons"], json!(["Open Git Log"]));
}

#[test]
fn publish_branch_item_publishes_and_sets_the_upstream() {
    let e = env();
    git(&e.ws, &["switch", "-q", "-c", "feature"]);
    commit(&e.ws, "f.txt", "f\n");
    let r = run(&e, &format!(
        "{READY}wait-for 20000 /statusTooltips/status.scm.sync == \"Publish Branch\"\n\
         dump-state {}\n\
         cmd git.publish\nwait-for 30000 /scm/sync/last/ok == true\n\
         wait-for 20000 /statusTooltips/status.scm.sync == \"Synchronize Changes\"\nsettle",
        e.root.join("before.json").display()
    ));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let before: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("before.json")).unwrap()).unwrap();
    assert_eq!(before["statusById"]["status.scm.sync"], "");
    assert_eq!(git(&e.ws, &["rev-parse", "--abbrev-ref", "feature@{upstream}"]).trim(), "origin/feature");
    assert_eq!(r.state["statusById"]["status.scm.sync"], "");
}

#[test]
fn push_without_upstream_offers_to_publish() {
    let e = env();
    git(&e.ws, &["switch", "-q", "-c", "topic"]);
    commit(&e.ws, "t.txt", "t\n");
    let r = run(&e, &format!(
        "{READY}cmd git.push\n\
         assert-state /modal/message \"The branch 'topic' has no remote branch. Would you like to publish this branch?\"\n\
         key left\nkey enter\nwait-for 30000 /scm/sync/last/ok == true\nsettle"
    ));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(git(&e.ws, &["rev-parse", "--abbrev-ref", "topic@{upstream}"]).trim(), "origin/topic");
}

#[test]
fn detached_head_and_no_remote_have_no_item() {
    let e = env();
    git(&e.ws, &["checkout", "-q", "--detach"]);
    let r = run(&e, &format!("{READY}wait-for 5000 /scm/sync/started == 0\nsettle"));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(r.state["statusById"]["status.scm.sync"].is_null(), "{}", r.state["statusById"]);
    // A branch with no upstream and no remote: no Publish item either.
    let e = env();
    git(&e.ws, &["remote", "remove", "origin"]);
    let r = run(&e, &format!("{READY}cmd git.fetch\nsettle"));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(r.state["statusById"]["status.scm.sync"].is_null(), "{}", r.state["statusById"]);
    assert!(toast_with(&r.state, "This repository has no remotes configured to fetch from.").is_some(), "{:?}", toasts(&r.state));
}

#[test]
fn restricted_mode_has_no_item_and_makes_no_network_call() {
    let e = env_with(false, json!({ "git.autofetch": true, "git.autofetchPeriod": 1 }));
    commit(&e.other, "o1.txt", "1\n");
    git(&e.other, &["push", "-q"]);
    let r = run(&e, &format!("{READY}cmd git.fetch\ncmd git.sync\ncmd git.pull\ncmd git.push\nwait 1500\nsettle"));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(r.state["statusById"]["status.scm.sync"].is_null(), "{}", r.state["statusById"]);
    assert_eq!(r.state["scm"]["sync"]["started"], 0);
    assert!(r.state["scm"]["sync"]["autofetchArmedMs"].is_null());
    assert!(!r.state["timers"].as_array().unwrap().contains(&json!(TIMER_AUTOFETCH)));
    assert!(toast_with(&r.state, "Restricted Mode").is_some(), "{:?}", toasts(&r.state));
    // Nothing reached the remote: no fetch happened.
    assert!(!e.ws.join(".git/FETCH_HEAD").exists());
    assert_eq!(git(&e.ws, &["rev-parse", "origin/main"]), git(&e.ws, &["rev-parse", "main"]));
}

#[test]
fn autofetch_off_costs_no_wakes() {
    let e = env();
    let r = run(&e, &format!(
        "blur\n{READY}wait-for 20000 {SYNC} != null\nwait-for 20000 /scm/worktrees/busy == false\nsettle\ndump-state {}\nwait 3000\n",
        e.root.join("a.json").display()
    ));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let a: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("a.json")).unwrap()).unwrap();
    assert_eq!(a["wakes"], r.state["wakes"], "wakes {} -> {}", a["wakes"], r.state["wakes"]);
    assert_eq!(a["redraws"], r.state["redraws"]);
    assert!(!r.state["timers"].as_array().unwrap().contains(&json!(TIMER_AUTOFETCH)));
    assert_eq!(r.state["scm"]["sync"]["autofetches"], 0);
}

#[test]
fn autofetch_on_arms_exactly_one_timer_and_fetches() {
    let e = env_with(true, json!({ "git.autofetch": true, "git.autofetchPeriod": 1 }));
    commit(&e.other, "o1.txt", "1\n");
    git(&e.other, &["push", "-q"]);
    let r = run(&e, &format!("{READY}wait-for 30000 {SYNC} == \"1\u{2193} 0\u{2191}\"\nwait-for 10000 /scm/sync/running == null\nsettle"));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let timers = r.state["timers"].as_array().unwrap();
    assert_eq!(timers.iter().filter(|t| **t == json!(TIMER_AUTOFETCH)).count(), 1, "{timers:?}");
    assert!(r.state["scm"]["sync"]["autofetches"].as_u64().unwrap() >= 1);
    assert_eq!(r.state["scm"]["sync"]["autofetchArmedMs"], 1000);
    // Autofetch is silent: no progress, no toast.
    assert!(toasts(&r.state).is_empty(), "{:?}", toasts(&r.state));
}

/// A loopback HTTP server that answers every request with 401 (credentials needed).
fn auth_server() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            use std::io::{Read, Write};
            let mut s = s;
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    port
}

#[test]
fn auth_failure_is_reported_fast_without_credentials_and_opens_a_terminal() {
    let e = env_with(true, json!({ "terminal.integrated.shell.linux": "/bin/bash", "terminal.integrated.shellArgs.linux": ["--norc", "--noprofile"] }));
    let port = auth_server();
    git(&e.ws, &["remote", "set-url", "origin", &format!("http://alice:s3cret@127.0.0.1:{port}/r.git")]);
    let t = std::time::Instant::now();
    let r = run(&e, &format!(
        "{READY}cmd git.fetch\nwait-for 30000 /scm/sync/last/ok == false\nsettle\n\
         dump-state {}\n\
         click-toast Open in Terminal\n\
         wait-term 20000 git fetch\nwait 300\nsettle",
        e.root.join("err.json").display()
    ));
    assert!(t.elapsed() < std::time::Duration::from_secs(90), "took {:?}", t.elapsed());
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let st: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("err.json")).unwrap()).unwrap();
    assert_eq!(st["scm"]["sync"]["last"]["error"], "Auth", "{}", st["scm"]["sync"]);
    let msg = format!("Git: Authentication failed for 'http://127.0.0.1:{port}/r.git");
    let t = toast_with(&st, &msg).unwrap_or_else(|| panic!("{:?}", toasts(&st)));
    assert!(t["message"].as_str().unwrap().ends_with("Configure a credential helper or SSH key, or run the command in the terminal."));
    assert_eq!(t["buttons"], json!(["Open in Terminal", "Open Git Log"]));
    // No credentials anywhere the user can see.
    let all = format!("{st}{}", r.state);
    assert!(!all.contains("s3cret") && !all.contains("alice"), "credentials leaked");
    // Typed, not run: the shell shows the command on its prompt line and nothing ran.
    let term = r.state["panelViews"].as_array().unwrap().iter().find(|v| v["id"] == "terminal").cloned().unwrap_or(Value::Null);
    let screen = term["state"]["screen"].to_string();
    assert!(screen.contains("git fetch"), "{screen}");
    assert!(!screen.contains("fatal:") && !screen.contains("Username"), "the command ran: {screen}");
}

/// The process `pid` is gone (or a zombie) within 5 s (Linux `/proc`).
#[cfg(unix)]
fn gone_soon(pid: u32) -> bool {
    let t = std::time::Instant::now();
    loop {
        let alive = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|s| s.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().next()).is_some_and(|st| st != "Z" && st != "X"))
            .unwrap_or(false);
        if !alive {
            return true;
        }
        if t.elapsed() > std::time::Duration::from_secs(5) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(unix)]
#[test]
fn cancel_kills_the_git_process_tree() {
    let e = env();
    let marker = e.root.join("ssh.pid");
    let fake = e.root.join("fake-ssh");
    std::fs::write(&fake, format!("#!/bin/sh\necho $$ > {}\nexec sleep 600\n", marker.display())).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(&e.ws, &["remote", "set-url", "origin", "ssh://example.invalid/r.git"]);
    git(&e.ws, &["config", "core.sshCommand", fake.to_str().unwrap()]);
    let r = run(&e, &format!(
        "{READY}cmd git.fetch\n\
         wait-for 20000 /toasts/0/message == \"Git: Fetching...\"\n\
         assert-state /statusTooltips/status.scm.sync \"Synchronizing Changes...\"\n\
         click-toast Cancel\nwait-for 20000 /scm/sync/running == null\nsettle"
    ));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["scm"]["sync"]["last"]["error"], "Cancelled");
    assert!(toasts(&r.state).is_empty(), "cancel is silent: {:?}", toasts(&r.state));
    let pid: u32 = std::fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
    assert!(gone_soon(pid), "the ssh helper survived the cancel");
}

#[test]
fn more_actions_menu_has_the_pull_push_submenu() {
    let e = env();
    let r = run(&e, &format!(
        "{READY}cmd workbench.view.scm\nsettle\ncmd git.showPullPushMenu {{\"x\": 300, \"y\": 100}}\nsettle"
    ));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let menu: Vec<String> = r.state["contextMenu"].as_array().unwrap().iter().map(|v| v.to_string()).collect();
    let text = menu.join("|");
    for l in ["Sync", "Pull", "Pull (Rebase)", "Push", "Fetch"] {
        assert!(text.contains(&format!("\"{l}\"")), "{text}");
    }
}

/// Screenshots for a visual check (`FERRUM_SHOTS=<dir> cargo test -p ferrum --test git_sync
/// -- --ignored screenshots`): the status bar with "2↓ 1↑", its tooltip, the sync
/// confirmation, the SCM view and the "Pull, Push" menu.
#[test]
#[ignore]
fn screenshots() {
    let Some(dir) = std::env::var_os("FERRUM_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let e = env();
    std::fs::write(e.ws.join("main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
    git(&e.ws, &["add", "-A"]);
    git(&e.ws, &["commit", "-qm", "main"]);
    git(&e.ws, &["push", "-q"]);
    git(&e.other, &["pull", "-q"]);
    commit(&e.other, "o1.txt", "1\n");
    commit(&e.other, "o2.txt", "2\n");
    git(&e.other, &["push", "-q"]);
    commit(&e.ws, "mine.txt", "m\n");
    let d = dir.display();
    let script = format!(
        "{READY}cmd git.fetch\nwait-for 30000 {SYNC} == \"2\u{2193} 1\u{2191}\"\n\
         cmd workbench.view.scm\nsettle\nshot {d}/statusbar-and-scm.png\n\
         hover-status status.scm.sync\nsettle\nshot {d}/statusbar-tooltip.png\n\
         cmd git.sync\nsettle\nadvance 500\nshot {d}/sync-confirm.png\nkey escape\nsettle\n\
         cmd git.showPullPushMenu {{\"x\": 230, \"y\": 90}}\nsettle\nshot {d}/pull-push-menu.png\nkey escape\n"
    );
    let state = e.root.join("shots.json");
    let sp = e.root.join("shots.txt");
    std::fs::write(&sp, format!("{}\ndump-state {}\n", deliberate(&script), state.display())).unwrap();
    let out = common::output(
        Command::new(env!("CARGO_BIN_EXE_ferrum"))
            .arg("--screenshot")
            .arg(dir.join("final.png"))
            .arg("--size")
            .arg("1280x720")
            .arg("--script")
            .arg(&sp)
            .arg(&e.ws)
            .arg(e.ws.join("main.rs"))
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", e.cfg.join("state"))
            .env("HOME", &e.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("FERRUM_LOG", "warn"),
    );
    assert!(out.status.success(), "{}", tail(&String::from_utf8_lossy(&out.stderr)));
}

// ---------------------------------------------------------------------------------- remote

#[cfg(unix)]
mod remote {
    use super::*;
    use std::sync::OnceLock;

    fn server_bin() -> PathBuf {
        static BIN: OnceLock<PathBuf> = OnceLock::new();
        BIN.get_or_init(|| {
            if let Some(p) = std::env::var_os("FERRUM_TEST_SERVER") {
                return PathBuf::from(p);
            }
            let exe = PathBuf::from(env!("CARGO_BIN_EXE_ferrum"));
            let p = exe.with_file_name("ferrum-server");
            if !p.is_file() {
                let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
                let st = Command::new(cargo).args(["build", "-p", "ferrum-server"]).status().expect("cargo build -p ferrum-server");
                assert!(st.success(), "building ferrum-server failed");
            }
            p
        })
        .clone()
    }

    fn record_remote_trust(e: &Env, trusted: bool) {
        let store = e.cfg.join("workspace-trust.json");
        let _ = std::fs::remove_file(&store);
        let id = ferrum::trust::identity_full(&e.ws);
        let key = format!("test+Ubuntu:{}", e.ws.display());
        ferrum::trust::record_key_to(&store, &key, id, trusted, None).unwrap();
    }

    fn run_remote(e: &Env, script: &str) -> Run {
        let state = e.root.join(format!("rstate-{}.json", n()));
        let sp = e.root.join(format!("rscript-{}.txt", n()));
        let prelude = "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n";
        std::fs::write(&sp, format!("{prelude}{}\ndump-state {}\n", deliberate(script), state.display())).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render")
            .arg("--script")
            .arg(&sp)
            .arg("--remote")
            .arg("test+direct:Ubuntu")
            .arg(&e.ws)
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", e.cfg.join("state"))
            .env("FERRUM_TEST_SERVER", server_bin())
            .env("HOME", &e.home)
            .env("SHELL", "/bin/sh")
            .env("XDG_DATA_HOME", e.root.join("xdg"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_SSH_COMMAND")
            .env("FERRUM_LOG", "warn");
        let out = common::output(&mut cmd);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        Run { code: out.status.code().unwrap_or(-1), err, state: v }
    }

    #[test]
    fn remote_fetch_counts_and_sync_pull_then_push() {
        let e = env_with(true, json!({}));
        record_remote_trust(&e, true);
        commit(&e.other, "o1.txt", "1\n");
        commit(&e.other, "o2.txt", "2\n");
        git(&e.other, &["push", "-q"]);
        commit(&e.ws, "mine.txt", "m\n");
        let r = run_remote(&e, &format!(
            "wait-for 30000 {SYNC} == \"0\u{2193} 1\u{2191}\"\n\
             cmd git.fetch\nwait-for 30000 {SYNC} == \"2\u{2193} 1\u{2191}\"\n\
             cmd git.sync\nwait-for 30000 /modal/message == \"This action will pull and push commits from and to 'origin/main'.\"\n\
             key left\nkey left\nkey enter\n\
             wait-for 30000 /scm/sync/last/op == \"Sync {{ rebase: false }}\"\nwait-for 30000 {SYNC} == \"\"\nsettle"
        ));
        assert_eq!(r.code, 0, "{}", tail(&r.err));
        assert_eq!(r.state["scm"]["sync"]["last"]["ok"], true, "{}", r.state["scm"]["sync"]);
        assert!(e.ws.join("o2.txt").exists());
        assert!(git(&e.origin, &["log", "--format=%s", "main"]).contains("mine.txt"));
        let out = output_state(&r.state);
        assert!(out["gitTail"].to_string().contains("> git push origin main:main"), "{out}");
    }

    #[test]
    fn remote_auth_failure_and_cancel() {
        let e = env_with(true, json!({}));
        record_remote_trust(&e, true);
        let port = auth_server();
        git(&e.ws, &["remote", "set-url", "origin", &format!("http://alice:s3cret@127.0.0.1:{port}/r.git")]);
        let r = run_remote(&e, &format!("wait-for 30000 {SYNC} != null\ncmd git.fetch\nwait-for 30000 /scm/sync/last/ok == false\nsettle"));
        assert_eq!(r.code, 0, "{}", tail(&r.err));
        assert_eq!(r.state["scm"]["sync"]["last"]["error"], "Auth", "{}", r.state["scm"]["sync"]);
        let t = toast_with(&r.state, &format!("Git: Authentication failed for 'http://127.0.0.1:{port}/r.git")).unwrap_or_else(|| panic!("{:?}", toasts(&r.state)));
        assert_eq!(t["buttons"], json!(["Open in Terminal", "Open Git Log"]));
        assert!(!r.state.to_string().contains("s3cret"));
        // Cancel on the server kills its git process tree.
        let marker = e.root.join("ssh.pid");
        let fake = e.root.join("fake-ssh");
        std::fs::write(&fake, format!("#!/bin/sh\necho $$ > {}\nexec sleep 600\n", marker.display())).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        git(&e.ws, &["remote", "set-url", "origin", "ssh://example.invalid/r.git"]);
        git(&e.ws, &["config", "core.sshCommand", fake.to_str().unwrap()]);
        let r = run_remote(&e, &format!(
            "wait-for 30000 {SYNC} != null\ncmd git.fetch\nwait-for 20000 /toasts/0/message == \"Git: Fetching...\"\n\
             click-toast Cancel\nwait-for 20000 /scm/sync/running == null\nsettle"
        ));
        assert_eq!(r.code, 0, "{}", tail(&r.err));
        assert_eq!(r.state["scm"]["sync"]["last"]["error"], "Cancelled");
        let pid: u32 = std::fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
        assert!(gone_soon(pid), "the ssh helper survived the cancel");
    }

    #[test]
    fn remote_restricted_has_no_item() {
        let e = env_with(false, json!({}));
        record_remote_trust(&e, false);
        let r = run_remote(&e, "wait-for 30000 /statusById/status.scm.branch != null\ncmd git.fetch\nsettle");
        assert_eq!(r.code, 0, "{}", tail(&r.err));
        assert!(r.state["statusById"]["status.scm.sync"].is_null());
        assert_eq!(r.state["scm"]["sync"]["started"], 0);
        assert!(!e.ws.join(".git/FETCH_HEAD").exists());
    }
}
