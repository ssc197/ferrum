//! Vault terminals in a remote window: the real `ferrum` in scripted headless mode, a real
//! `ferrum-server` as the host's (`--remote test+direct:<name>`: a child process on this machine),
//! `/bin/bash` started by that server, and programs of that shell calling the address in their own
//! `FERRUM_VAULT_URL`: a port of the server's. Every service is
//! `ferrum_vault::fake_http::FakeServer` on `127.0.0.1`.
#![cfg(target_os = "linux")]

mod vault_env;

use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::hub as say;
use ferrum_vault::model::{Auth, Template};
use ferrum_vault::seal::TerminalUse;
use ferrum_vault::secret::SecretValue;
use ferrum_vault::store::VaultDir;
use ferrum_vault::vault_file::{Unlock, VaultFile};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use vault_env::*;

const NAME: &str = "staging-api";
const KEY: &str = "sk-canary-4417-terminal-0123456789";
/// `ask.sh OUT METHOD URL [header...]`: one request, its whole answer in OUT (complete once OUT is
/// there; `refused`: nobody listens; empty: closed without an answer).
const ASK: &str = r#"out=$1; method=$2; url=${3#http://}; shift 3
at=${url%%/*}; path=/${url#*/}
{ exec 3<>"/dev/tcp/${at%:*}/${at#*:}"; } 2>/dev/null || { echo refused >"$out.part"; mv "$out.part" "$out"; exit; }
trap '' PIPE
{ printf '%s %s HTTP/1.1\r\nHost: %s\r\n' "$method" "$path" "$at"
  for h; do printf '%s\r\n' "$h"; done
  printf '\r\n'; } >&3 2>/dev/null
cat <&3 >"$out.part" 2>/dev/null
mv "$out.part" "$out"
"#;

const NEW: &str = "cmd workbench.action.terminal.newWithVault\n";
const READY: &str = "wait-term 20000 $\n";
const LOST: &str = "cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\n";
const BACK: &str = "cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nsettle\n";

/// The server binary (built when missing, as `tests/remote.rs` does).
fn server_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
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

fn service() -> FakeServer {
    FakeServer::start(Script::default()).expect("the fake server")
}

/// The window's folder key of `ws` on the host.
fn remote_folder(ws: &Path) -> String {
    format!("WSL: Ubuntu:{}", ws.display())
}

/// The folder trusted on the host, bash without the user's files, one key ([`NAME`]) at `origin`,
/// on for the Vault terminals of the folder on the host, with variables of its own.
fn setup_on(origin: &str) -> Env {
    let e = env();
    let folder = remote_folder(&e.ws);
    setup(e, origin, &folder)
}

/// [`setup_on`] with the key on for the terminals of `folder`.
fn setup(e: Env, origin: &str, folder: &str) -> Env {
    settings(&e, shell_settings(true));
    std::fs::write(e.root.join("ask.sh"), ASK).unwrap();
    let trust = format!("test+Ubuntu:{}", e.ws.display());
    ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &trust, ferrum::trust::identity_full(&e.ws), true, None).unwrap();
    let mut t: Template = ferrum_vault::model::quick_template(NAME, &format!("{origin}/api"), Auth::Bearer { token: "token".into() }, true).expect("a quick template");
    t.limits.per_second = 100;
    t.limits.concurrent = 8;
    seed(&e, &[t], &[(&format!("{NAME}/default"), &[("token", KEY)])]);
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).expect("the vault directory");
    let pass = SecretValue::from_str_copy(PASS);
    let mut vault = VaultFile::open(dir.root(), Unlock::Passphrase(&pass)).expect("open the vault");
    let mut copy = vault.sealed().cloned().unwrap_or_default();
    copy.edit_terminal(folder, NAME, |u| *u = TerminalUse { on: true, address: Some("STRIPE_BASE_URL".into()), dummy: Some("STRIPE_API_KEY".into()) });
    vault.apply_sealed(Vec::new(), Some(copy)).expect("the vault write");
    e
}

fn shell_settings(vault: bool) -> Value {
    json!({"terminal.integrated.shell.linux": "/bin/bash", "terminal.integrated.shellArgs.linux": ["--norc", "--noprofile"], "ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": vault})
}

/// The app with the folder opened on the host; `vars`: more environment of it and of the server.
fn run_on_host(e: &Env, script: &str, vars: &[(&str, &str)]) -> String {
    let script = format!("wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n{script}");
    let mut cmd = app_command(e, &script, false, false, &[]);
    cmd.arg("--remote").arg("test+direct:Ubuntu").arg(&e.ws);
    cmd.env("FERRUM_TEST_SERVER", server_bin()).env("SHELL", "/bin/sh").env("PATH", "/usr/bin:/bin").env("XDG_DATA_HOME", e.root.join("xdg")).env("XDG_CONFIG_HOME", e.root.join("xdg-config"));
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{text}");
    text
}

/// Run the app while `f` acts from outside.
fn run_beside<R>(e: &Env, script: &str, f: impl FnOnce() -> R) -> R {
    std::thread::scope(|s| {
        let app = s.spawn(|| run_on_host(e, script, &[]));
        let r = f();
        app.join().expect("the app's runner");
        r
    })
}

/// The view shown, the vault open, a Vault terminal with a waiting shell.
fn opened() -> String {
    format!("{SHOWN}{}{NEW}{READY}", unlock())
}

fn line(t: &str) -> String {
    format!("type {t}\\n\n")
}

fn ask(e: &Env, name: &str, method: &str, url: &str, headers: &str) -> String {
    line(&format!("bash {0}/ask.sh {0}/{name} {method} \"{url}\" {headers}", e.root.display())) + &wait_file(e, name)
}

fn wait_file(e: &Env, name: &str) -> String {
    line(&format!("while [ ! -e {}/{name} ]; do sleep 0.05; done; echo got-{}", e.root.display(), name.replace('.', "-"))) + &format!("wait-term 20000 \\ngot-{}\n", name.replace('.', "-"))
}

/// The address of the active terminal in `url.txt`.
fn tell_url(e: &Env) -> String {
    line(&format!("echo $FERRUM_VAULT_URL >{0}/url.part; mv {0}/url.part {0}/url.txt", e.root.display()))
}

fn read(e: &Env, name: &str) -> String {
    std::fs::read_to_string(e.root.join(name)).unwrap_or_else(|x| panic!("{name}: {x}"))
}

fn wait_for_file(e: &Env, name: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !e.root.join(name).exists() {
        assert!(Instant::now() < deadline, "{name} was not written");
        std::thread::sleep(Duration::from_millis(20));
    }
    read(e, name).trim().to_string()
}

fn refusal(answer: &str) -> (u16, String, String) {
    let status = answer.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or_default();
    let body: Value = answer.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str(b).ok()).unwrap_or_default();
    let s = |k: &str| body["ferrum_error"][k].as_str().unwrap_or_default().to_string();
    (status, s("code"), s("message"))
}

/// Nothing came back: nobody listened, or the connection was closed without a byte.
fn nothing(answer: &str) -> bool {
    answer.is_empty() || answer == "refused\n"
}

fn tabs(s: &Value) -> Vec<Value> {
    s["panelViews"][1]["state"]["tabs"].as_array().cloned().unwrap_or_default()
}

fn t<'a>(s: &'a Value, k: &str) -> &'a Value {
    &s["vault"]["terminals"][k]
}

fn said(s: &Value, words: &str) -> usize {
    s["notifications"].as_array().into_iter().flatten().filter(|n| n.as_str().is_some_and(|n| n.contains(words))).count()
}

/// A request of this test's own process: a program of the same user on the host that no terminal
/// started.
fn ask_from_outside(url: &str, path: &str) -> String {
    let (at, token) = url.strip_prefix("http://").and_then(|u| u.split_once('/')).unwrap_or_else(|| panic!("{url}"));
    let Ok(mut s) = std::net::TcpStream::connect(at) else { return "refused\n".into() };
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let _ = s.write_all(format!("GET /{token}{path} HTTP/1.1\r\nHost: {at}\r\n\r\n").as_bytes());
    let mut out = Vec::new();
    match s.read_to_end(&mut out) {
        Ok(_) => {}
        Err(x) => assert_eq!(x.kind(), std::io::ErrorKind::ConnectionReset, "{x}"),
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn holds(bytes: &[u8], s: &str) -> bool {
    bytes.windows(s.len()).any(|w| w == s.as_bytes())
}

fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        match f.file_type().unwrap() {
            t if t.is_dir() => out.extend(files_under(&f.path())),
            t if t.is_file() => out.push((f.path(), std::fs::read(f.path()).unwrap())),
            _ => {}
        }
    }
    out
}

// ------------------------------------------------------------------ a program reads

/// A copy of every byte that crosses the link, each way, beside what the shell and the host's disk
/// have: the address is there, the key is nowhere.
#[test]
fn a_program_on_the_host_reads_and_the_key_never_goes_there() {
    use std::os::unix::fs::PermissionsExt;
    let srv = service();
    let e = setup_on(&srv.origin());
    let tap = e.root.join("tap-server");
    std::fs::write(&tap, format!("#!/bin/sh\ntee '{0}/to-host.bin' | '{1}' \"$@\" 2>'{0}/server.log' | tee '{0}/from-host.bin'\n", e.root.display(), server_bin().display())).unwrap();
    std::fs::set_permissions(&tap, std::fs::Permissions::from_mode(0o755)).unwrap();
    let s = format!(
        "{}{}{}{}{}wait-for 10000 /vault/terminals/requests == 3\n{}",
        opened(),
        ask(&e, "a.txt", "GET", "$STRIPE_BASE_URL/echo", ""),
        ask(&e, "b.txt", "GET", "$STRIPE_BASE_URL/echo-json", "\"Authorization: Bearer $STRIPE_API_KEY\""),
        ask(&e, "h.txt", "HEAD", "$FERRUM_VAULT_URL/staging-api/echo", ""),
        line(&format!("env >{0}/env.part; mv {0}/env.part {0}/env.txt", e.root.display())) + &wait_file(&e, "env.txt"),
        dump(&e, "s.json"),
    );
    let out = run_on_host(&e, &s, &[("FERRUM_TEST_SERVER", &tap.to_string_lossy()), ("FERRUM_SERVER_LOG", "trace")]);
    for f in ["a.txt", "b.txt", "h.txt"] {
        assert!(read(&e, f).contains(" 200 "), "{f}: {}", read(&e, f));
    }
    let sent = srv.requests();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|r| r.header("authorization") == Some(&format!("Bearer {KEY}"))), "Ferrum added the key");
    let env = read(&e, "env.txt");
    let var = |n: &str| env.lines().find_map(|l| l.strip_prefix(&format!("{n}="))).map(str::to_string).unwrap_or_default();
    let url = var("FERRUM_VAULT_URL");
    assert_eq!(var("FERRUM_REMOTE"), "1", "the host's shell");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let token = url.rsplit('/').next().unwrap_or_default().to_string();
    assert_eq!(token.len(), 43, "32 bytes");
    assert_eq!(var("STRIPE_BASE_URL"), format!("{url}/staging-api"));
    assert_eq!(var("STRIPE_API_KEY"), ferrum::vault::terminals::FAKE_KEY);
    let bytes = |n: &str| std::fs::read(e.root.join(n)).unwrap_or_else(|x| panic!("{n}: {x}"));
    let (to, from, log) = (bytes("to-host.bin"), bytes("from-host.bin"), bytes("server.log"));
    // the copies are the link's bytes: the token went over, a request and its answer came through
    assert!(holds(&to, &token) && holds(&to, "method: GET") && holds(&from, "GET /k/"));
    assert!(holds(&log, "vault terminal: listening"));
    let state = state(&e, "s.json");
    let all = [("the link to the host", &to), ("the link from the host", &from), ("the server's log", &log)];
    // (as a plain text, and as a request would carry it in base64)
    let forms = [KEY.to_string(), base64(KEY.as_bytes())];
    for form in &forms {
        for (what, b) in all {
            assert!(!holds(b, form), "the key is in {what}");
        }
        for (what, text) in [("env", &env), ("answer", &read(&e, "a.txt")), ("answer", &read(&e, "b.txt")), ("output", &out), ("state", &state.to_string())] {
            assert!(!text.contains(form.as_str()), "the key is in the {what}");
        }
        for (p, b) in files_under(&e.root) {
            assert!(!holds(&b, form), "{} holds the key", p.display());
        }
    }
    assert!(!holds(&log, &token) && !out.contains(&token) && !state.to_string().contains(&token), "the token is in a log or the state");
    for (p, b) in files_under(&e.cfg) {
        assert!(!holds(&b, &token), "{} holds the token", p.display());
    }
    assert_eq!((&tabs(&state)[0]["vault"], t(&state, "open")), (&json!("Vault: "), &json!(1)));
}

fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    // whole groups only: what stands in any longer text that starts the same
    b.as_chunks::<3>().0.iter().flat_map(|c| {
        let n = u32::from(c[0]) << 16 | u32::from(c[1]) << 8 | u32::from(c[2]);
        [18, 12, 6, 0].map(|s| A[(n >> s & 63) as usize] as char)
    }).collect()
}

// ------------------------------------------------------------------ who may call

/// The server lets in only the programs of the terminal's own shell: not another program of the
/// user on that host, not another Vault terminal's, not a plain terminal's.
#[test]
fn only_the_terminal_s_own_programs_get_in() {
    let srv = service();
    let e = setup_on(&srv.origin());
    let theirs = "$(cat URL)/staging-api/echo".replace("URL", &e.root.join("url.txt").display().to_string());
    let s = format!(
        "{}{}{}{NEW}wait-for 10000 /vault/terminals/open == 2\n{READY}{}cmd workbench.action.terminal.new\nwait-for 10000 /panelViews/1/state/tabs/2/exited == null\n{READY}{}{}{}",
        opened(),
        ask(&e, "own.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", ""),
        tell_url(&e) + &wait_file(&e, "url.txt") + &wait_file(&e, "outside-done"),
        ask(&e, "other.txt", "GET", &theirs, ""),
        line(&format!("echo \"v=${{FERRUM_VAULT_URL:-none}}${{STRIPE_BASE_URL:-none}}\" >{}/plain-env.txt", e.root.display())),
        ask(&e, "plain.txt", "GET", &theirs, ""),
        dump(&e, "s.json"),
    );
    let outside = run_beside(&e, &s, || {
        let url = wait_for_file(&e, "url.txt");
        let r = ask_from_outside(&url, "/staging-api/echo");
        std::fs::write(e.root.join("outside-done"), "x").unwrap();
        r
    });
    assert!(read(&e, "own.txt").contains(" 200 "), "{}", read(&e, "own.txt"));
    for (who, a) in [("outside", outside), ("another Vault terminal", read(&e, "other.txt")), ("a plain terminal", read(&e, "plain.txt"))] {
        assert_eq!(a, "", "{who}: closed with nothing");
    }
    assert_eq!(read(&e, "plain-env.txt"), "v=nonenone\n");
    assert_eq!(srv.requests().len(), 1);
    assert_eq!(t(&state(&e, "s.json"), "requests"), 1, "no request of a stranger crossed the link");
}

/// The switch is per folder, and a folder on the host is not the folder of the same path here.
#[test]
fn the_switch_of_a_local_folder_is_not_the_remote_one_s() {
    let srv = service();
    // (the same path, as a local window names it)
    let e = env();
    let local = e.ws.to_string_lossy().into_owned();
    let e = setup(e, &srv.origin(), &local);
    let select = cmd("vault.test.select", json!({"key": format!("t:{NAME}")})) + "settle\nwait 200\n";
    let on = cmd("vault.test.confirmed", json!({"command": "vault.allowInTerminals", "args": {"template": NAME, "on": true, "confirmed": true}})) + "settle\nwait 500\n";
    let s = format!(
        "{}{}{select}{}{on}{}{}",
        opened(),
        ask(&e, "off.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", ""),
        dump(&e, "off.json"),
        ask(&e, "on.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", ""),
        dump(&e, "on.json"),
    );
    run_on_host(&e, &s, &[]);
    // (the vault's refusal, not the listener's of an unknown address)
    let off = refusal(&read(&e, "off.txt"));
    assert!(off.0 == 404 && !off.2.is_empty() && off.2 != "no such address", "{off:?}");
    assert!(read(&e, "on.txt").contains(" 200 "), "{}", read(&e, "on.txt"));
    let details = |f: &str| state(&e, f)["vault"]["tree"]["list"].as_array().into_iter().flatten().filter_map(|r| r["text"].as_str().map(str::to_string)).collect::<Vec<_>>().join(" ");
    assert!(details("off.json").contains(ferrum::vault::card::TERMINALS_OFF), "{}", details("off.json"));
    // the terminal opened in the folder on the host with no key allowed there said how to allow one
    assert_eq!(said(&state(&e, "off.json"), ferrum::vault::terminals::NO_KEY_ALLOWED), 1);
    assert!(details("on.json").contains("only programs started in the terminal are let in"), "{}", details("on.json"));
    assert_eq!(srv.requests().len(), 1);
}

// ------------------------------------------------------------------ the end of an address

/// An app that still has the real key: its first request ends that terminal's address for good,
/// and says why. A new terminal works.
#[test]
fn a_program_that_sends_the_real_key_ends_its_terminal_s_address() {
    let srv = service();
    let e = setup_on(&srv.origin());
    let url = "$FERRUM_VAULT_URL/staging-api/echo";
    let s = format!(
        "{}{}{}{}{NEW}{READY}{}{}",
        opened(),
        ask(&e, "key.txt", "GET", url, &format!("\"Authorization: Bearer {KEY}\"")),
        ask(&e, "after.txt", "GET", url, ""),
        dump(&e, "ended.json"),
        ask(&e, "new.txt", "GET", url, ""),
        dump(&e, "new.json"),
    );
    run_on_host(&e, &s, &[]);
    assert_eq!(refusal(&read(&e, "key.txt")), (403, "secret_in_request".into(), say::TERMINAL_KEY_SENT.into()), "the last answer arrives");
    // (the port stays taken while the shell lives: closed, not refused)
    assert_eq!(read(&e, "after.txt"), "");
    let s = state(&e, "ended.json");
    assert_eq!((t(&s, "open"), &tabs(&s)[0]["vault"], said(&s, "sent a stored key itself")), (&json!(0), &json!("Vault (ended): "), 1));
    assert!(read(&e, "new.txt").contains(" 200 "));
    assert_eq!(t(&state(&e, "new.json"), "open"), 1);
    assert_eq!(srv.requests().len(), 1);
}

/// Whatever a request is refused for, one with a stored key in it ends the address for good; the
/// same request without the key ends nothing.
#[test]
fn a_stored_key_ends_the_address_on_every_route_and_method() {
    let srv = service();
    let e = setup_on(&srv.origin());
    std::fs::write(e.root.join("raw.sh"), RAW).unwrap();
    let raw = |name: &str| line(&format!("bash {0}/raw.sh {0}/{name}.txt {0}/{name}.req", e.root.display())) + &wait_file(&e, &format!("{name}.txt"));
    let mut s = opened();
    let (with, without) = (refused_with(KEY), refused_with("not-a-stored-key"));
    for (name, req, _) in &without {
        std::fs::write(e.root.join(format!("plain-{name}.req")), req).unwrap();
        s += &raw(&format!("plain-{name}"));
    }
    s += "assert-state /vault/terminals/open 1\n";
    for (name, req, _) in &with {
        std::fs::write(e.root.join(format!("{name}.req")), req).unwrap();
        s += &format!("{NEW}{READY}wait-for 10000 /vault/terminals/open == 2\n{}wait-for 10000 /vault/terminals/open == 1\n", raw(name));
        s += &ask(&e, &format!("after-{name}.txt"), "GET", "$FERRUM_VAULT_URL/staging-api/echo", "");
        s += "cmd workbench.action.terminal.kill\nsettle\n";
    }
    run_on_host(&e, &s, &[]);
    for (name, _, status) in &without {
        let r = refusal(&read(&e, &format!("plain-{name}.txt")));
        assert!(r.0 == *status && r.1 != "secret_in_request", "{name}: {r:?}");
    }
    for (name, _, _) in &with {
        let r = refusal(&read(&e, &format!("{name}.txt")));
        assert_eq!(r, (403, "secret_in_request".into(), say::TERMINAL_KEY_SENT.into()), "{name}");
        assert!(!read(&e, &format!("after-{name}.txt")).contains(" 200 "), "{name}: the address is over");
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
}

/// What the shell leaves running on the host keeps nothing: the port is closed.
#[test]
fn the_address_ends_with_the_shell_and_with_the_tab() {
    let srv = service();
    for (name, end) in [("tab", "cmd workbench.action.terminal.kill\n".to_string()), ("shell", line("exit 3")), ("clean", line("exit"))] {
        let e = setup_on(&srv.origin());
        let left = line(&format!("(trap '' HUP; while [ ! -e {0}/go ]; do sleep 0.05; done; exec bash {0}/ask.sh {0}/late.txt GET $FERRUM_VAULT_URL/staging-api/echo) >/dev/null 2>&1 &", e.root.display()));
        let s = format!(
            "{}{}{left}{end}wait-for 10000 /vault/terminals/open == 0\nwait 500\nwrite-file {} x\nwait 1500\n{}",
            opened(),
            tell_url(&e) + &wait_file(&e, "url.txt"),
            e.root.join("go").display(),
            dump(&e, "s.json")
        );
        let outside = run_beside(&e, &s, || {
            wait_for_file(&e, "go");
            ask_from_outside(&wait_for_file(&e, "url.txt"), "/staging-api/echo")
        });
        assert_eq!(outside, "refused\n", "{name}: nobody listens any more");
        assert!(std::fs::read_to_string(e.root.join("late.txt")).map_or(true, |a| nothing(&a)), "{name}");
        assert!(tabs(&state(&e, "s.json")).iter().all(|x| x["vault"] == "Vault (ended): "), "{name}");
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
}

/// Trust removed, Vault off, the window shared: the address ends while the shell lives on, and
/// does not come back with what ended it undone.
#[test]
fn trust_removed_vault_off_and_a_shared_window_end_the_address() {
    let srv = service();
    for (what, end, undo) in [
        ("trust", "cmd workbench.trust.set {\"trusted\": false}\n".to_string(), "cmd workbench.trust.set {\"trusted\": true}\n".to_string()),
        ("feature", format!("write-file CFG {}\n", shell_settings(false)), format!("write-file CFG {}\nwait-state 10000 /features/vault/on true\n", shell_settings(true))),
        ("sharing", "cmd ferrum.collab.start {\"linkFile\": \"LINK\"}\nwait-for 20000 /collab/role == \"host\"\n".to_string(), String::new()),
    ] {
        let e = setup_on(&srv.origin());
        let cfg = |s: String| s.replace("CFG", &e.cfg.join("settings.json").display().to_string()).replace("LINK", &e.root.join("link.txt").display().to_string());
        let slow = line(&format!("bash {0}/ask.sh {0}/slow.txt GET \"$FERRUM_VAULT_URL/staging-api/slow?ms=60000\" &", e.root.display()));
        let s = format!(
            "{}{slow}wait-for 10000 /vault/terminals/requests == 1\n{}wait-for 20000 /vault/terminals/open == 0\n{}{}settle\ncmd workbench.action.terminal.focus\n{}{}{}",
            opened(),
            cfg(end),
            dump(&e, "ended.json"),
            cfg(undo),
            wait_file(&e, "slow.txt"),
            ask(&e, "a.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", ""),
            dump(&e, "s.json")
        );
        run_on_host(&e, &s, &[("FERRUM_TEST_COLLAB", "1")]);
        assert!(!read(&e, "slow.txt").contains(" 200 "), "{what}: the request under way ended");
        assert!(nothing(&read(&e, "a.txt")), "{what}: {}", read(&e, "a.txt"));
        assert_eq!(tabs(&state(&e, "s.json"))[0]["vault"], "Vault (ended): ", "{what}");
        assert_eq!(said(&state(&e, "ended.json"), "stopped working"), 1, "{what}: it is said");
    }
    assert!(srv.requests().iter().all(|r| r.target.contains("slow")));
}

/// The connection drops: the user is told and the title says so; the old address answers nobody,
/// not after the reconnect either, where only a new terminal has one.
#[test]
fn a_lost_connection_ends_the_address_for_good() {
    let srv = service();
    let e = setup_on(&srv.origin());
    let s = format!(
        "{}{}{LOST}settle\n{}{BACK}{}{}{NEW}{READY}{}{}",
        opened(),
        ask(&e, "a.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", "") + &tell_url(&e) + &wait_file(&e, "url.txt"),
        dump(&e, "lost.json"),
        dump(&e, "back.json"),
        format_args!("write-file {} x\nwait 1000\n", e.root.join("go").display()),
        ask(&e, "old.txt", "GET", &format!("$(cat {})/staging-api/echo", e.root.join("url.txt").display()), "") + &ask(&e, "new.txt", "GET", "$FERRUM_VAULT_URL/staging-api/echo", ""),
        dump(&e, "s.json"),
    );
    let outside = run_beside(&e, &s, || {
        wait_for_file(&e, "go");
        ask_from_outside(&wait_for_file(&e, "url.txt"), "/staging-api/echo")
    });
    assert!(read(&e, "a.txt").contains(" 200 "));
    let lost = state(&e, "lost.json");
    assert_eq!((t(&lost, "open"), &tabs(&lost)[0]["vault"]), (&json!(0), &json!("Vault (ended): ")));
    assert_eq!(said(&lost, "stopped working. There is no connection to this window's host. Reconnect, then open a new Vault terminal."), 1, "{}", lost["notifications"]);
    assert_eq!((t(&lost, "whyNot").as_str().is_some_and(|w| w.contains("Reconnect")), t(&state(&e, "back.json"), "open")), (true, &json!(0)));
    assert!(nothing(&outside) && nothing(&read(&e, "old.txt")), "{outside} {}", read(&e, "old.txt"));
    assert!(read(&e, "new.txt").contains(" 200 "), "{}", read(&e, "new.txt"));
    assert_eq!(srv.requests().len(), 2);
}

#[test]
fn another_folder_on_the_host_ends_the_address() {
    let srv = service();
    let e = setup_on(&srv.origin());
    let other = e.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let trust = format!("test+Ubuntu:{}", other.display());
    ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &trust, ferrum::trust::identity_full(&other), true, None).unwrap();
    let open_other = format!("cmd workbench.action.files.openFolder\nwait-for 5000 /quickInput/mode != null\nkey ctrl+a\ntype {}/\nwait-for 10000 /quickInput/items/0 == \"Open this folder\"\nsettle\nkey enter\n", other.display());
    let s = format!(
        "{}{}{}wait-for 15000 /vault/terminals/open == 0\nwrite-file {} x\nwait 1500\n{}",
        opened(),
        tell_url(&e) + &wait_file(&e, "url.txt"),
        open_other,
        e.root.join("go").display(),
        dump(&e, "s.json")
    );
    let outside = run_beside(&e, &s, || {
        wait_for_file(&e, "go");
        ask_from_outside(&wait_for_file(&e, "url.txt"), "/staging-api/echo")
    });
    assert!(nothing(&outside), "{outside}");
    assert!(srv.requests().is_empty());
}

// ------------------------------------------------------------------ an older server; local terminals

/// A server that cannot check the callers gets no Vault terminal, not even a plain one in its
/// place; its ordinary terminals work as before.
#[test]
fn an_older_server_is_asked_to_be_updated() {
    let e = setup_on("http://127.0.0.1:9");
    let s = format!("{SHOWN}{}{NEW}settle\nwait 300\n{}cmd workbench.action.terminal.new\n{READY}{}{}", unlock(), dump(&e, "none.json"), line("echo \"v=${FERRUM_VAULT_URL:-none}\"") + "wait-term 10000 \\nv=none\n", dump(&e, "s.json"));
    run_on_host(&e, &s, &[("FERRUM_SERVER_WITHOUT_CAPS", "vault-terminals")]);
    let s = state(&e, "none.json");
    assert_eq!(said(&s, "Reconnect to update the Ferrum server to use Vault terminals here."), 1, "{}", s["notifications"]);
    assert_eq!((tabs(&s).len(), t(&s, "listening")), (0, &json!(false)));
    assert_eq!(tabs(&state(&e, "s.json"))[0]["vault"], Value::Null);
}

/// A local terminal of a remote window is an ordinary shell of this machine.
#[test]
fn a_local_terminal_of_the_window_has_no_address() {
    let e = setup_on("http://127.0.0.1:9");
    let show = line("echo \"v=${FERRUM_VAULT_URL:-none}${STRIPE_BASE_URL:-none}${FERRUM_REMOTE:-here}\"") + "wait-term 10000 \\nv=nonenonehere\n";
    let s = format!("{}cmd workbench.action.terminal.newLocal\nwait-for 10000 /panelViews/1/state/tabs/1/exited == null\n{READY}{show}{}", opened(), dump(&e, "s.json"));
    run_on_host(&e, &s, &[]);
    assert_eq!(tabs(&state(&e, "s.json")).iter().map(|x| x["vault"].clone()).collect::<Vec<_>>(), [json!("Vault: "), Value::Null]);
}
